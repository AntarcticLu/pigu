//! Mobile remote dot-command parser supporting ASCII `.` and full-width Chinese `。` / `．`.

/// Parsed mobile inbound message action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MobileCommand {
    /// `.help` / `.h`
    Help,
    /// `.status`
    Status,
    /// `.project` / `.p` (`list`, `switch <target>`, `new <path>`)
    Project {
        /// Sub-action (`list`, `switch`, `new`).
        sub: String,
        /// Optional target argument.
        arg: String,
    },
    /// `.chat` / `.c` / `.session` (`list`, `new`, `switch`, `history`, `undo`, `name`, `delete`, `compact`)
    Chat {
        /// Sub-action.
        sub: String,
        /// Optional argument.
        arg: String,
    },
    /// `.model` / `.m` (`list`, `switch <spec>`, `effort <level>`)
    Model {
        /// Sub-action.
        sub: String,
        /// Optional argument.
        arg: String,
    },
    /// `.shell` / `.sh <command>`
    Shell {
        /// Command line to run in active workspace.
        command: String,
    },
    /// `.stop` / `.abort`
    Stop,
    /// `.skip` (skip/cancel queued items)
    Skip,
    /// `.ps` / `.btw` / `.steer <text>` (steer active run)
    Steer {
        /// Steering text.
        text: String,
    },
    /// `.log` / `.progress` (toggle or show verbosity)
    Log {
        /// Optional level (`quiet` | `normal` | `verbose`).
        arg: String,
    },
    /// `.send` / `.file <path>` (send workspace file back to IM chat)
    SendFile {
        /// Relative or absolute file path.
        path: String,
    },
    /// `.whoami`
    Whoami,
    /// `.access` / `.acl` (`list`, `add <id>`, `remove <id>`, `whoami`)
    Access {
        /// Sub-action.
        sub: String,
        /// Optional user ID argument.
        arg: String,
    },
    /// `.allow` / `.always` / `.deny` (reply to a pending permission request).
    Approve {
        /// Decision (`once`, `always`, `reject`).
        decision: String,
        /// Optional specific permission request ID.
        id: String,
    },
    /// Unrecognized dot-command (replies with friendly usage hint instead of forwarding to LLM).
    Unknown {
        /// Original unrecognized command head.
        raw: String,
    },
    /// Regular natural-language prompt forwarded to the active Pigu session.
    Prompt {
        /// Prompt text.
        text: String,
    },
}

/// Parses an inbound chat text message into a [`MobileCommand`].
///
/// Supports ASCII `.`, Chinese full-width `。` and `．`, and `/` shortcuts for core commands.
#[must_use]
pub fn parse_mobile_input(raw: &str) -> MobileCommand {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return MobileCommand::Prompt {
            text: String::new(),
        };
    }

    let stripped = trimmed
        .strip_prefix('.')
        .or_else(|| trimmed.strip_prefix('。'))
        .or_else(|| trimmed.strip_prefix('．'));

    let Some(body) = stripped else {
        return MobileCommand::Prompt {
            text: trimmed.to_owned(),
        };
    };

    let body = body.trim();
    if body.is_empty() {
        return MobileCommand::Help;
    }
    // Ellipsis messages like `...hello` or `..` are natural text, not dot-commands.
    if body.starts_with('.') || body.starts_with('。') || body.starts_with('．') {
        return MobileCommand::Prompt {
            text: trimmed.to_owned(),
        };
    }

    let mut parts = body.splitn(2, char::is_whitespace);
    let head = parts.next().unwrap_or_default().to_ascii_lowercase();
    let rest = parts.next().unwrap_or_default().trim();

    match head.as_str() {
        "help" | "h" | "?" => MobileCommand::Help,
        "status" => MobileCommand::Status,
        "whoami" => MobileCommand::Whoami,
        "stop" | "abort" | "cancel" => MobileCommand::Stop,
        "skip" => MobileCommand::Skip,
        "allow" | "approve" | "once" | "y" | "yes" => MobileCommand::Approve {
            decision: "once".to_owned(),
            id: rest.to_owned(),
        },
        "always" => MobileCommand::Approve {
            decision: "always".to_owned(),
            id: rest.to_owned(),
        },
        "deny" | "reject" | "n" | "no" => MobileCommand::Approve {
            decision: "reject".to_owned(),
            id: rest.to_owned(),
        },
        "ps" | "btw" | "steer" => MobileCommand::Steer {
            text: rest.to_owned(),
        },
        "log" | "progress" => MobileCommand::Log {
            arg: rest.to_owned(),
        },
        "send" | "file" => MobileCommand::SendFile {
            path: rest.to_owned(),
        },
        "shell" | "sh" | "bash" => MobileCommand::Shell {
            command: rest.to_owned(),
        },
        "new" => MobileCommand::Chat {
            sub: "new".to_owned(),
            arg: rest.to_owned(),
        },
        "list" => MobileCommand::Chat {
            sub: "list".to_owned(),
            arg: rest.to_owned(),
        },
        "history" => MobileCommand::Chat {
            sub: "history".to_owned(),
            arg: rest.to_owned(),
        },
        "undo" => MobileCommand::Chat {
            sub: "undo".to_owned(),
            arg: rest.to_owned(),
        },
        "compact" => MobileCommand::Chat {
            sub: "compact".to_owned(),
            arg: rest.to_owned(),
        },
        "project" | "p" => {
            if let Some(q) = rest.strip_prefix('?') {
                MobileCommand::Project {
                    sub: "search".to_owned(),
                    arg: q.trim().to_owned(),
                }
            } else {
                let (sub, arg) = split_sub_arg(rest, "list");
                match sub.as_str() {
                    "list" | "ls" | "switch" | "use" | "new" | "search" | "remote" | "local" => {
                        MobileCommand::Project { sub, arg }
                    }
                    _ => MobileCommand::Project {
                        sub: "switch".to_owned(),
                        arg: rest.to_owned(),
                    },
                }
            }
        }
        "chat" | "c" | "session" | "s" => {
            let (sub, arg) = split_sub_arg(rest, "list");
            match sub.as_str() {
                "list" | "ls" | "new" | "switch" | "use" | "history" | "name" | "rename"
                | "compact" | "delete" | "rm" | "undo" => MobileCommand::Chat { sub, arg },
                _ => MobileCommand::Chat {
                    sub: "switch".to_owned(),
                    arg: rest.to_owned(),
                },
            }
        }
        "model" | "m" => {
            if rest.is_empty() {
                MobileCommand::Model {
                    sub: "list".to_owned(),
                    arg: String::new(),
                }
            } else {
                let (first, tail) = split_sub_arg(rest, "list");
                match first.as_str() {
                    "list" | "ls" => MobileCommand::Model {
                        sub: "list".to_owned(),
                        arg: tail,
                    },
                    "switch" | "use" | "set" => MobileCommand::Model {
                        sub: "switch".to_owned(),
                        arg: tail,
                    },
                    "effort" | "variant" => MobileCommand::Model {
                        sub: "effort".to_owned(),
                        arg: tail,
                    },
                    _ => MobileCommand::Model {
                        sub: "switch".to_owned(),
                        arg: rest.to_owned(),
                    },
                }
            }
        }
        "access" | "acl" => {
            let (sub, arg) = split_sub_arg(rest, "list");
            MobileCommand::Access { sub, arg }
        }
        _ => MobileCommand::Unknown { raw: head },
    }
}

fn split_sub_arg(rest: &str, default_sub: &str) -> (String, String) {
    let trimmed = rest.trim();
    if trimmed.is_empty() {
        return (default_sub.to_owned(), String::new());
    }
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let sub = parts.next().unwrap_or(default_sub).to_ascii_lowercase();
    let arg = parts.next().unwrap_or_default().trim().to_owned();
    (sub, arg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ascii_and_chinese_fullwidth_dot_commands() {
        assert_eq!(parse_mobile_input(".help"), MobileCommand::Help);
        assert_eq!(parse_mobile_input("。help"), MobileCommand::Help);
        assert_eq!(parse_mobile_input("．status"), MobileCommand::Status);
        assert_eq!(
            parse_mobile_input(".p switch 2"),
            MobileCommand::Project {
                sub: "switch".into(),
                arg: "2".into()
            }
        );
        assert_eq!(
            parse_mobile_input("。m pigutoken/claude-sonnet-4-6"),
            MobileCommand::Model {
                sub: "switch".into(),
                arg: "pigutoken/claude-sonnet-4-6".into()
            }
        );
        assert_eq!(
            parse_mobile_input(".sh git status"),
            MobileCommand::Shell {
                command: "git status".into()
            }
        );
        assert_eq!(
            parse_mobile_input("hello pigu"),
            MobileCommand::Prompt {
                text: "hello pigu".into()
            }
        );
    }
}
