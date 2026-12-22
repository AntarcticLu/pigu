//! Cross-platform native PTY manager built on `portable-pty`, supporting both
//! location-scoped `/api/pty` and session-scoped `/api/experimental/persistent-pty`.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::Engine;
use pigu_schema::pty::{
    PersistentPtyCreateInput, PersistentPtyCursor, PersistentPtyInfo, PersistentPtyOutputRange,
    PersistentPtyReadResult, PersistentPtyScreen, PersistentPtySnapshot, PersistentPtyUpdateInput,
    PtyConnectToken, PtyCreateInput, PtyInfo, PtySize, PtyStatus, PtyUpdateInput, TitlePatch,
};
use portable_pty::{CommandBuilder, MasterPty, PtySize as NativePtySize, native_pty_system};
use tokio::sync::broadcast;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::error::{HostError, HostResult};

const BUFFER_LIMIT_BYTES: usize = 2 * 1024 * 1024;
const EXITED_LIMIT: usize = 25;
const TICKET_TTL_SECS: u64 = 60;
const TICKET_CAPACITY: usize = 10_000;
const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;

/// Live events pushed from a PTY session to attached WebSocket clients.
#[derive(Debug, Clone)]
pub enum PtyStreamEvent {
    /// Raw terminal output bytes emitted by the child process.
    Output {
        /// New output chunk.
        data: Vec<u8>,
        /// Absolute byte offset immediately after `data`.
        end_offset: u64,
    },
    /// Terminal dimensions changed by a controller.
    Resized {
        /// New column count.
        cols: u16,
        /// New row count.
        rows: u16,
        /// Base64 checkpoint bytes (usually recent screen bytes).
        checkpoint_b64: String,
    },
    /// Active controller attachment changed.
    ControllerChanged {
        /// New controller attachment ID.
        attachment_id: Option<String>,
    },
    /// Terminal display title changed.
    TitleChanged {
        /// New display title.
        title: String,
    },
    /// Child process exited.
    Exited {
        /// Process exit code.
        exit_code: u32,
    },
    /// Session was explicitly deleted or shut down.
    Closed,
}

/// Replay snapshot + live stream subscription returned by [`PtyManager::attach`].
pub struct PtyAttachment {
    /// Terminal metadata at attach time.
    pub info: PersistentPtyInfo,
    /// Assigned attachment role (`"controller"` or `"observer"`).
    pub role: String,
    /// Monotonic attachment generation counter.
    pub generation: u64,
    /// Requested byte offset.
    pub requested_offset: u64,
    /// Oldest retained byte offset.
    pub available_offset: u64,
    /// Latest byte offset included in `replay`.
    pub end_offset: u64,
    /// True if `requested_offset < available_offset`.
    pub truncated: bool,
    /// Retained output bytes from `max(requested_offset, available_offset)` to `end_offset`.
    pub replay: Vec<u8>,
    /// Live broadcast subscription for subsequent output and control events.
    pub rx: broadcast::Receiver<PtyStreamEvent>,
}

struct PtySession {
    info: PersistentPtyInfo,
    default_title: String,
    location_dir: String,
    /// Retained output ring buffer ending at `total_bytes`.
    buffer: VecDeque<u8>,
    total_bytes: u64,
    generation: u64,
    controller_attachment_id: Option<String>,
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    killer: Option<Box<dyn portable_pty::ChildKiller + Send + Sync>>,
    events_tx: broadcast::Sender<PtyStreamEvent>,
}

#[derive(Default)]
struct PtyRegistry {
    sessions: HashMap<String, Arc<Mutex<PtySession>>>,
    exited_order: VecDeque<String>,
    last_controlled_by_session: HashMap<String, String>,
}

/// Thread-safe native PTY session registry shared across HTTP & WebSocket handlers.
#[derive(Clone, Default)]
pub struct PtyManager {
    registry: Arc<Mutex<PtyRegistry>>,
}

impl PtyManager {
    /// Creates an empty native PTY manager.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Lists location-scoped PTY sessions (`/api/pty`).
    #[must_use]
    pub fn list_location(&self, location_dir: &str) -> Vec<PtyInfo> {
        let Ok(reg) = self.registry.lock() else {
            return Vec::new();
        };
        let norm = normalize_dir_key(location_dir);
        reg.sessions
            .values()
            .filter_map(|entry| {
                let s = entry.lock().ok()?;
                if normalize_dir_key(&s.location_dir) != norm {
                    return None;
                }
                Some(to_basic_pty_info(&s.info))
            })
            .collect()
    }

    /// Lists persistent PTY sessions belonging to `session_id`.
    #[must_use]
    pub fn list_session(&self, session_id: &str) -> Vec<PersistentPtyInfo> {
        let Ok(reg) = self.registry.lock() else {
            return Vec::new();
        };
        let mut out: Vec<PersistentPtyInfo> = reg
            .sessions
            .values()
            .filter_map(|entry| {
                let s = entry.lock().ok()?;
                (s.info.session_id == session_id).then(|| s.info.clone())
            })
            .collect();
        out.sort_by(|a, b| a.id.cmp(&b.id));
        out
    }

    /// Fetches one location-scoped PTY descriptor.
    pub fn get_basic(&self, pty_id: &str) -> HostResult<PtyInfo> {
        Ok(to_basic_pty_info(&self.get_persistent(pty_id)?))
    }

    /// Fetches one persistent PTY descriptor.
    pub fn get_persistent(&self, pty_id: &str) -> HostResult<PersistentPtyInfo> {
        let session = self.find_session(pty_id)?;
        let guard = session.lock().map_err(|_| HostError::PtyNotFound {
            pty_id: pty_id.to_owned(),
        })?;
        Ok(guard.info.clone())
    }

    /// Spawns a new location-scoped PTY (`/api/pty`).
    pub fn create_location(
        &self,
        location_dir: &str,
        input: &PtyCreateInput,
    ) -> HostResult<PtyInfo> {
        let persistent_input = PersistentPtyCreateInput {
            command: input.command.clone(),
            args: input.args.clone().unwrap_or_default(),
            cwd: input.cwd.clone(),
            title: input.title.clone().unwrap_or_default(),
            env: input.env.clone().unwrap_or_default(),
            size: None,
        };
        let info = self.spawn_session("location", location_dir, &persistent_input)?;
        Ok(to_basic_pty_info(&info))
    }

    /// Spawns a new session-scoped persistent PTY (`/api/experimental/session/:id/terminal`).
    pub fn create_persistent(
        &self,
        session_id: &str,
        fallback_cwd: &str,
        input: &PersistentPtyCreateInput,
    ) -> HostResult<PersistentPtyInfo> {
        self.spawn_session(session_id, fallback_cwd, input)
    }

    /// Updates a location-scoped PTY's title and/or viewport size.
    pub fn update_basic(&self, pty_id: &str, input: &PtyUpdateInput) -> HostResult<PtyInfo> {
        let title_patch = match &input.title {
            Some(t) if !t.is_empty() => TitlePatch::Set(t.clone()),
            _ => TitlePatch::Unchanged,
        };
        let updated = self.update_persistent(
            pty_id,
            &PersistentPtyUpdateInput {
                attachment_id: None,
                size: input.size,
                title: title_patch,
            },
        )?;
        Ok(to_basic_pty_info(&updated))
    }

    /// Resizes and/or renames a persistent PTY session.
    pub fn update_persistent(
        &self,
        pty_id: &str,
        input: &PersistentPtyUpdateInput,
    ) -> HostResult<PersistentPtyInfo> {
        let session = self.find_session(pty_id)?;
        let mut guard = session.lock().map_err(|_| HostError::PtyNotFound {
            pty_id: pty_id.to_owned(),
        })?;

        if let Some(size) = input.size
            && size.cols > 0
            && size.rows > 0
            && guard.info.status == PtyStatus::Running
        {
            resize_locked(&mut guard, size.cols, size.rows);
        }

        match &input.title {
            TitlePatch::Unchanged => {}
            TitlePatch::Clear => {
                let fallback = guard.default_title.clone();
                guard.info.user_title = None;
                guard.info.title.clone_from(&fallback);
                let _ = guard
                    .events_tx
                    .send(PtyStreamEvent::TitleChanged { title: fallback });
            }
            TitlePatch::Set(new_title) => {
                guard.info.user_title = Some(new_title.clone());
                guard.info.title.clone_from(new_title);
                let _ = guard.events_tx.send(PtyStreamEvent::TitleChanged {
                    title: new_title.clone(),
                });
            }
        }

        Ok(guard.info.clone())
    }

    /// Applies a control/resize frame from a WebSocket attachment.
    pub fn control(
        &self,
        pty_id: &str,
        attachment_id: &str,
        cols: u16,
        rows: u16,
    ) -> HostResult<()> {
        let session = self.find_session(pty_id)?;
        let session_id = {
            let mut guard = session.lock().map_err(|_| HostError::PtyNotFound {
                pty_id: pty_id.to_owned(),
            })?;
            if guard.controller_attachment_id.as_deref() != Some(attachment_id) {
                guard.controller_attachment_id = Some(attachment_id.to_owned());
                let _ = guard.events_tx.send(PtyStreamEvent::ControllerChanged {
                    attachment_id: Some(attachment_id.to_owned()),
                });
            }
            if cols > 0 && rows > 0 && guard.info.status == PtyStatus::Running {
                resize_locked(&mut guard, cols, rows);
            }
            guard.info.session_id.clone()
        };
        if let Ok(mut reg) = self.registry.lock() {
            reg.last_controlled_by_session
                .insert(session_id, pty_id.to_owned());
        }
        Ok(())
    }

    /// Writes keyboard input bytes to a running PTY (and resizes if `size` differs).
    pub fn write_input(
        &self,
        pty_id: &str,
        attachment_id: Option<&str>,
        size: Option<PtySize>,
        data: &[u8],
    ) -> HostResult<()> {
        let session = self.find_session(pty_id)?;
        let mut guard = session.lock().map_err(|_| HostError::PtyNotFound {
            pty_id: pty_id.to_owned(),
        })?;
        if guard.info.status != PtyStatus::Running {
            return Ok(());
        }
        if let Some(att) = attachment_id
            && guard.controller_attachment_id.as_deref() != Some(att)
        {
            guard.controller_attachment_id = Some(att.to_owned());
            let _ = guard.events_tx.send(PtyStreamEvent::ControllerChanged {
                attachment_id: Some(att.to_owned()),
            });
        }
        if let Some(sz) = size
            && sz.cols > 0
            && sz.rows > 0
            && guard.info.size != sz
        {
            resize_locked(&mut guard, sz.cols, sz.rows);
        }
        if !data.is_empty() {
            let _ = guard.writer.write_all(data);
            let _ = guard.writer.flush();
        }
        Ok(())
    }

    /// Captures a restore snapshot of a persistent PTY (`GET /api/experimental/persistent-pty/:id/snapshot`).
    pub fn snapshot(&self, pty_id: &str) -> HostResult<PersistentPtySnapshot> {
        let session = self.find_session(pty_id)?;
        let guard = session.lock().map_err(|_| HostError::PtyNotFound {
            pty_id: pty_id.to_owned(),
        })?;
        let raw_bytes: Vec<u8> = guard.buffer.iter().copied().collect();
        // Bound restore checkpoint to last 64 KiB so terminal attach stays snappy.
        let checkpoint_slice = if raw_bytes.len() > 64 * 1024 {
            &raw_bytes[raw_bytes.len() - 64 * 1024..]
        } else {
            &raw_bytes
        };
        let checkpoint = base64::engine::general_purpose::STANDARD.encode(checkpoint_slice);
        let text = String::from_utf8_lossy(checkpoint_slice).into_owned();
        Ok(PersistentPtySnapshot {
            info: guard.info.clone(),
            text,
            checkpoint,
            cursor: PersistentPtyCursor::default(),
        })
    }

    /// Reads the last `lines` of the session's most recently controlled terminal.
    #[must_use]
    pub fn read_session_terminal(
        &self,
        session_id: &str,
        lines: Option<usize>,
    ) -> Option<PersistentPtyReadResult> {
        let target_id = {
            let reg = self.registry.lock().ok()?;
            reg.last_controlled_by_session
                .get(session_id)
                .filter(|id| reg.sessions.contains_key(*id))
                .cloned()
                .or_else(|| {
                    reg.sessions.values().find_map(|entry| {
                        let s = entry.lock().ok()?;
                        (s.info.session_id == session_id).then(|| s.info.id.clone())
                    })
                })?
        };

        let session = self.find_session(&target_id).ok()?;
        let guard = session.lock().ok()?;
        let raw: Vec<u8> = guard.buffer.iter().copied().collect();
        let full_text = String::from_utf8_lossy(&raw);
        let row_limit = lines.unwrap_or_else(|| usize::from(guard.info.size.rows));
        let collected: Vec<&str> = full_text.lines().collect();
        let start = collected.len().saturating_sub(row_limit);
        let text = collected[start..].join("\n");

        Some(PersistentPtyReadResult {
            pty_id: guard.info.id.clone(),
            title: guard.info.title.clone(),
            cwd: guard.info.cwd.clone(),
            foreground_process: guard.info.foreground_process.clone(),
            screen: PersistentPtyScreen {
                text,
                cols: guard.info.size.cols,
                rows: guard.info.size.rows,
                cursor: PersistentPtyCursor::default(),
            },
        })
    }

    /// Attaches a WebSocket client to a PTY session, returning retained replay bytes and a live stream.
    pub fn attach(
        &self,
        pty_id: &str,
        cursor: Option<i64>,
        attachment_id: &str,
        requested_role: &str,
        takeover: bool,
    ) -> HostResult<PtyAttachment> {
        let session = self.find_session(pty_id)?;
        let mut guard = session.lock().map_err(|_| HostError::PtyNotFound {
            pty_id: pty_id.to_owned(),
        })?;

        let end = guard.total_bytes;
        let avail = end.saturating_sub(guard.buffer.len() as u64);
        let requested_offset = match cursor {
            Some(-1) => end,
            Some(v) if v >= 0 => u64::try_from(v).unwrap_or(0),
            _ => avail,
        };
        let truncated = requested_offset < avail;
        let effective_start = requested_offset.max(avail).min(end);
        let skip = usize::try_from(effective_start.saturating_sub(avail)).unwrap_or(0);
        let replay: Vec<u8> = guard.buffer.iter().skip(skip).copied().collect();

        let wants_controller = requested_role != "observer";
        let become_controller =
            wants_controller && (guard.controller_attachment_id.is_none() || takeover);
        let role = if become_controller {
            guard.controller_attachment_id = Some(attachment_id.to_owned());
            "controller".to_owned()
        } else if guard.controller_attachment_id.as_deref() == Some(attachment_id) {
            "controller".to_owned()
        } else {
            "observer".to_owned()
        };

        guard.generation += 1;
        let rx = guard.events_tx.subscribe();

        Ok(PtyAttachment {
            info: guard.info.clone(),
            role,
            generation: guard.generation,
            requested_offset,
            available_offset: avail,
            end_offset: end,
            truncated,
            replay,
            rx,
        })
    }

    /// Terminates and removes a PTY session.
    pub fn remove(&self, pty_id: &str) -> HostResult<()> {
        let removed = {
            let mut reg = self.registry.lock().map_err(|_| HostError::PtyNotFound {
                pty_id: pty_id.to_owned(),
            })?;
            let entry = reg.sessions.remove(pty_id);
            reg.exited_order.retain(|id| id != pty_id);
            entry
        };
        let Some(session) = removed else {
            return Err(HostError::PtyNotFound {
                pty_id: pty_id.to_owned(),
            });
        };
        teardown_session(&session);
        Ok(())
    }

    /// Terminates all active PTY sessions cleanly (called on server shutdown).
    pub fn shutdown_all(&self) {
        let sessions: Vec<Arc<Mutex<PtySession>>> = {
            let Ok(mut reg) = self.registry.lock() else {
                return;
            };
            reg.exited_order.clear();
            reg.last_controlled_by_session.clear();
            reg.sessions.drain().map(|(_, v)| v).collect()
        };
        for session in sessions {
            teardown_session(&session);
        }
    }

    fn find_session(&self, pty_id: &str) -> HostResult<Arc<Mutex<PtySession>>> {
        let reg = self.registry.lock().map_err(|_| HostError::PtyNotFound {
            pty_id: pty_id.to_owned(),
        })?;
        reg.sessions
            .get(pty_id)
            .cloned()
            .ok_or_else(|| HostError::PtyNotFound {
                pty_id: pty_id.to_owned(),
            })
    }

    fn spawn_session(
        &self,
        session_id: &str,
        fallback_cwd: &str,
        input: &PersistentPtyCreateInput,
    ) -> HostResult<PersistentPtyInfo> {
        let cwd = input
            .cwd
            .as_deref()
            .filter(|c| !c.trim().is_empty())
            .unwrap_or(fallback_cwd);
        let cwd_path = Path::new(cwd);
        if !cwd_path.is_dir() {
            return Err(HostError::InvalidInput {
                message: format!("Working directory does not exist: {cwd}"),
                kind: Some("invalid_cwd".into()),
                field: Some("cwd".into()),
            });
        }

        let size = input.size.unwrap_or(PtySize {
            cols: DEFAULT_COLS,
            rows: DEFAULT_ROWS,
        });
        let (command, args) = resolve_shell_command(input.command.as_deref(), &input.args);

        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(NativePtySize {
                rows: size.rows.max(1),
                cols: size.cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|err| HostError::Unavailable {
                service: "pigu-pty".into(),
                message: format!("failed to allocate PTY: {err}"),
            })?;

        let mut cmd = CommandBuilder::new(&command);
        cmd.args(&args);
        cmd.cwd(cwd_path);
        cmd.env("TERM", "xterm-256color");
        cmd.env("PIGU_TERMINAL", "1");
        if cfg!(windows) {
            cmd.env("LC_ALL", "C.UTF-8");
            cmd.env("LC_CTYPE", "C.UTF-8");
            cmd.env("LANG", "C.UTF-8");
        }
        for (k, v) in &input.env {
            cmd.env(k, v);
        }

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|err| HostError::Unavailable {
                service: "pigu-pty".into(),
                message: format!("failed to spawn shell `{command}`: {err}"),
            })?;
        drop(pair.slave);

        let pid = child.process_id().unwrap_or(0);
        let killer = child.clone_killer();
        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| HostError::Unavailable {
                service: "pigu-pty".into(),
                message: format!("failed to open PTY reader: {err}"),
            })?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| HostError::Unavailable {
                service: "pigu-pty".into(),
                message: format!("failed to open PTY writer: {err}"),
            })?;

        let raw_uuid = Uuid::new_v4().simple().to_string();
        let id = format!("pty_{}", &raw_uuid[..16]);
        let default_title = if input.title.trim().is_empty() {
            format!("Terminal {}", &id[id.len().saturating_sub(4)..])
        } else {
            input.title.trim().to_owned()
        };

        let info = PersistentPtyInfo {
            id: id.clone(),
            title: default_title.clone(),
            command,
            args,
            cwd: cwd.to_owned(),
            status: PtyStatus::Running,
            pid,
            exit_code: None,
            session_id: session_id.to_owned(),
            user_title: None,
            foreground_process: None,
            size,
            output: PersistentPtyOutputRange { head: 0, tail: 0 },
        };

        let (events_tx, _) = broadcast::channel(512);
        let session = Arc::new(Mutex::new(PtySession {
            info: info.clone(),
            default_title,
            location_dir: fallback_cwd.to_owned(),
            buffer: VecDeque::with_capacity(16 * 1024),
            total_bytes: 0,
            generation: 0,
            controller_attachment_id: None,
            master: pair.master,
            writer,
            killer: Some(killer),
            events_tx,
        }));

        if let Ok(mut reg) = self.registry.lock() {
            reg.sessions.insert(id.clone(), Arc::clone(&session));
            reg.last_controlled_by_session
                .insert(session_id.to_owned(), id.clone());
        }

        // Background reader thread pumping PTY output bytes into the ring buffer + broadcast.
        let reader_session = Arc::clone(&session);
        let reader_id = id.clone();
        std::thread::Builder::new()
            .name(format!("pigu-pty-rd-{}", &id[..id.len().min(10)]))
            .spawn(move || {
                let mut chunk = [0_u8; 8192];
                loop {
                    match reader.read(&mut chunk) {
                        Ok(0) => break,
                        Ok(n) => {
                            let data = chunk[..n].to_vec();
                            let Ok(mut guard) = reader_session.lock() else {
                                break;
                            };
                            guard.total_bytes += n as u64;
                            guard.buffer.extend(&data);
                            if guard.buffer.len() > BUFFER_LIMIT_BYTES {
                                let excess = guard.buffer.len() - BUFFER_LIMIT_BYTES;
                                guard.buffer.drain(..excess);
                            }
                            let tail = guard.total_bytes;
                            let head = tail.saturating_sub(guard.buffer.len() as u64);
                            guard.info.output = PersistentPtyOutputRange { head, tail };
                            let _ = guard.events_tx.send(PtyStreamEvent::Output {
                                data,
                                end_offset: tail,
                            });
                        }
                        Err(err) => {
                            debug!(pty_id = %reader_id, "pty reader closed: {err}");
                            break;
                        }
                    }
                }
            })
            .map_err(HostError::Io)?;

        // Background waiter thread tracking child exit code and enforcing EXITED_LIMIT retention.
        let waiter_session = Arc::clone(&session);
        let waiter_registry = Arc::clone(&self.registry);
        let waiter_id = id.clone();
        std::thread::Builder::new()
            .name(format!("pigu-pty-wt-{}", &id[..id.len().min(10)]))
            .spawn(move || {
                let exit_code = match child.wait() {
                    Ok(status) => status.exit_code(),
                    Err(err) => {
                        warn!(pty_id = %waiter_id, "failed waiting on pty child: {err}");
                        1
                    }
                };
                if let Ok(mut guard) = waiter_session.lock()
                    && guard.info.status == PtyStatus::Running
                {
                    guard.info.status = PtyStatus::Exited;
                    guard.info.exit_code = Some(exit_code);
                    guard.killer = None;
                    let _ = guard.events_tx.send(PtyStreamEvent::Exited { exit_code });
                }
                if let Ok(mut reg) = waiter_registry.lock() {
                    reg.exited_order.push_back(waiter_id);
                    while reg.exited_order.len() > EXITED_LIMIT {
                        if let Some(oldest) = reg.exited_order.pop_front()
                            && let Some(old_session) = reg.sessions.remove(&oldest)
                        {
                            teardown_session(&old_session);
                        }
                    }
                }
            })
            .map_err(HostError::Io)?;

        Ok(info)
    }
}

fn resize_locked(guard: &mut PtySession, cols: u16, rows: u16) {
    let new_size = PtySize { cols, rows };
    if guard.info.size == new_size {
        return;
    }
    if guard
        .master
        .resize(NativePtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .is_ok()
    {
        guard.info.size = new_size;
        let raw: Vec<u8> = guard.buffer.iter().copied().collect();
        let slice = if raw.len() > 16 * 1024 {
            &raw[raw.len() - 16 * 1024..]
        } else {
            &raw
        };
        let checkpoint_b64 = base64::engine::general_purpose::STANDARD.encode(slice);
        let _ = guard.events_tx.send(PtyStreamEvent::Resized {
            cols,
            rows,
            checkpoint_b64,
        });
    }
}

fn teardown_session(session: &Arc<Mutex<PtySession>>) {
    if let Ok(mut guard) = session.lock() {
        if let Some(mut killer) = guard.killer.take() {
            let _ = killer.kill();
        }
        let _ = guard.events_tx.send(PtyStreamEvent::Closed);
    }
}

fn to_basic_pty_info(info: &PersistentPtyInfo) -> PtyInfo {
    PtyInfo {
        id: info.id.clone(),
        title: info.title.clone(),
        command: info.command.clone(),
        args: info.args.clone(),
        cwd: info.cwd.clone(),
        status: info.status,
        pid: info.pid,
        exit_code: info.exit_code,
    }
}

fn resolve_shell_command(explicit: Option<&str>, extra_args: &[String]) -> (String, Vec<String>) {
    let command = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(default_login_shell, str::to_owned);

    let mut args = extra_args.to_vec();
    if !cfg!(windows) {
        let lower = command.to_ascii_lowercase();
        let supports_login = lower.ends_with("zsh")
            || lower.ends_with("bash")
            || lower.ends_with("fish")
            || lower.ends_with("/sh");
        if supports_login && !args.iter().any(|a| a == "-l" || a == "--login") {
            args.push("-l".into());
        }
    }
    (command, args)
}

fn default_login_shell() -> String {
    if cfg!(windows) {
        if let Ok(comspec) = std::env::var("COMSPEC")
            && !comspec.trim().is_empty()
        {
            return comspec;
        }
        return "powershell.exe".into();
    }
    if let Ok(shell) = std::env::var("SHELL")
        && Path::new(&shell).is_file()
    {
        return shell;
    }
    for candidate in ["/bin/zsh", "/bin/bash", "/bin/sh"] {
        if Path::new(candidate).is_file() {
            return candidate.to_owned();
        }
    }
    "/bin/sh".into()
}

fn normalize_dir_key(dir: &str) -> String {
    dir.trim().trim_end_matches(['/', '\\']).to_owned()
}

/// Single-use short-lived WebSocket connect ticket store (60s TTL).
#[derive(Clone, Default)]
pub struct TicketStore {
    tickets: Arc<Mutex<HashMap<String, StoredTicket>>>,
}

struct StoredTicket {
    pty_id: String,
    directory: Option<String>,
    expires_at: Instant,
}

impl TicketStore {
    /// Creates an empty ticket store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Issues a single-use ticket scoped to `pty_id` and optional `directory`.
    #[must_use]
    pub fn issue(&self, pty_id: &str, directory: Option<&str>) -> PtyConnectToken {
        let ticket = Uuid::new_v4().to_string();
        let now = Instant::now();
        if let Ok(mut guard) = self.tickets.lock() {
            if guard.len() >= TICKET_CAPACITY {
                guard.retain(|_, v| v.expires_at > now);
            }
            guard.insert(
                ticket.clone(),
                StoredTicket {
                    pty_id: pty_id.to_owned(),
                    directory: directory.map(normalize_dir_key),
                    expires_at: now + Duration::from_secs(TICKET_TTL_SECS),
                },
            );
        }
        PtyConnectToken {
            ticket,
            expires_in: u32::try_from(TICKET_TTL_SECS).unwrap_or(60),
        }
    }

    /// Atomically consumes a ticket if it exists, has not expired, and matches `pty_id` & `directory`.
    #[must_use]
    pub fn consume(&self, ticket: &str, pty_id: &str, directory: Option<&str>) -> bool {
        let Ok(mut guard) = self.tickets.lock() else {
            return false;
        };
        let Some(entry) = guard.get(ticket) else {
            return false;
        };
        let now = Instant::now();
        let dir_matches = match (&entry.directory, directory) {
            (None, _) => true,
            (Some(expected), Some(actual)) => expected == &normalize_dir_key(actual),
            (Some(_), None) => false,
        };
        let valid = entry.expires_at > now && entry.pty_id == pty_id && dir_matches;
        if valid {
            guard.remove(ticket);
            true
        } else {
            if entry.expires_at <= now {
                guard.remove(ticket);
            }
            false
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn ticket_store_is_single_use_and_scoped() {
        let store = TicketStore::new();
        let token = store.issue("pty_1", Some("/tmp/repo"));
        assert!(!store.consume(&token.ticket, "pty_2", Some("/tmp/repo")));
        assert!(!store.consume(&token.ticket, "pty_1", Some("/tmp/other")));
        assert!(store.consume(&token.ticket, "pty_1", Some("/tmp/repo")));
        assert!(!store.consume(&token.ticket, "pty_1", Some("/tmp/repo")));
    }

    #[test]
    fn spawns_native_pty_and_captures_output() {
        let dir = TempDir::new().unwrap();
        let mgr = PtyManager::new();
        let (cmd, args) = if cfg!(windows) {
            (
                "cmd.exe".to_owned(),
                vec!["/C".into(), "echo pigu-pty-ok".into()],
            )
        } else {
            (
                "/bin/sh".to_owned(),
                vec!["-c".into(), "echo pigu-pty-ok".into()],
            )
        };
        let info = mgr
            .create_persistent(
                "ses_test",
                &dir.path().display().to_string(),
                &PersistentPtyCreateInput {
                    command: Some(cmd),
                    args,
                    cwd: Some(dir.path().display().to_string()),
                    title: "Test Term".into(),
                    env: HashMap::new(),
                    size: Some(PtySize { cols: 80, rows: 24 }),
                },
            )
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_output = false;
        while Instant::now() < deadline {
            let snap = mgr.snapshot(&info.id).unwrap();
            if snap.text.contains("pigu-pty-ok") {
                saw_output = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(saw_output, "expected PTY output to contain pigu-pty-ok");
        mgr.remove(&info.id).unwrap();
    }
}
