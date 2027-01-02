//! Built-in tool implementations bundled into every Pigu agent session.

pub mod fs_tools;
pub mod meta_tools;
pub mod search_tools;
pub mod shell_tool;
pub mod ui_tools;
pub mod web_tools;

use std::sync::Arc;

use crate::traits::Tool;

/// Returns all standard built-in tools (`read`, `write`, `edit`, `patch`, `glob`, `grep`, `shell`,
/// `webfetch`, `websearch`, `todo`, `question`, `memory_*`, `skill`, `render_html`).
#[must_use]
pub fn all_builtin_tools() -> Vec<Arc<dyn Tool>> {
    vec![
        Arc::new(fs_tools::ReadTool),
        Arc::new(fs_tools::WriteTool),
        Arc::new(fs_tools::EditTool),
        Arc::new(fs_tools::PatchTool),
        Arc::new(search_tools::GlobTool),
        Arc::new(search_tools::GrepTool),
        Arc::new(shell_tool::ShellTool),
        Arc::new(web_tools::WebFetchTool),
        Arc::new(web_tools::WebSearchTool),
        Arc::new(meta_tools::TodoTool),
        Arc::new(meta_tools::QuestionTool),
        Arc::new(meta_tools::MemoryListTool),
        Arc::new(meta_tools::MemorySaveTool),
        Arc::new(meta_tools::MemoryDeleteTool),
        Arc::new(meta_tools::SkillTool),
        Arc::new(ui_tools::RenderHtmlTool),
    ]
}
