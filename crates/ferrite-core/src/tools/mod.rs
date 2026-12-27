pub mod command;
pub mod diff_ops;
pub mod file_ops;
pub mod project;
pub mod registry;

// Re-export Registry and protocol tool types so existing imports remain stable.
pub use ferrite_protocol::{ToolDefinition, ToolEvent, ToolGroup, ToolOutputStats, ToolResult};
pub use registry::ToolRegistry;

use std::str::FromStr;
use std::sync::Arc;

pub type ToolEventSink = Arc<dyn Fn(ToolEvent) + Send + Sync>;

// ---------------------------------------------------------------------------
// ToolName enum — compile-time safe tool routing across all 4 toolset groups
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolName {
    // Core (always active)
    ReadFile,
    WriteFile,
    ReplaceInFile,
    SearchFiles,
    ListFiles,
    ReadBlob,
    EnableToolset,
    // Code engine
    CodeOutline,
    RepoMap,
    ApplyDiff,
    ListDiff,
    GetFileDiff,
    ExecuteCommand,
    Compile,
    RunTests,
    CreateProject,
    // Document engine (lazy-loaded)
    DocInspect,
    DocRead,
    DocCreate,
    DocPatch,
    PdfMerge,
    PdfSplit,
    // Image engine (lazy-loaded)
    ImageInspect,
    ImageEdit,
    ImageComposite,
    ImageAnnotate,
    ImageBatch,
    SvgToPng,
    ImageUnderstand,
}

impl ToolName {
    /// Return the canonical string name used in the tool registry / API.
    pub fn as_str(&self) -> &'static str {
        match self {
            ToolName::ReadFile => "read_file",
            ToolName::WriteFile => "write_file",
            ToolName::ReplaceInFile => "replace_in_file",
            ToolName::SearchFiles => "search_files",
            ToolName::ListFiles => "list_files",
            ToolName::ReadBlob => "read_blob",
            ToolName::EnableToolset => "enable_toolset",
            ToolName::CodeOutline => "code_outline",
            ToolName::RepoMap => "repo_map",
            ToolName::ApplyDiff => "apply_diff",
            ToolName::ListDiff => "list_diff",
            ToolName::GetFileDiff => "get_file_diff",
            ToolName::ExecuteCommand => "execute_command",
            ToolName::Compile => "compile",
            ToolName::RunTests => "run_tests",
            ToolName::CreateProject => "create_project",
            ToolName::DocInspect => "doc_inspect",
            ToolName::DocRead => "doc_read",
            ToolName::DocCreate => "doc_create",
            ToolName::DocPatch => "doc_patch",
            ToolName::PdfMerge => "pdf_merge",
            ToolName::PdfSplit => "pdf_split",
            ToolName::ImageInspect => "image_inspect",
            ToolName::ImageEdit => "image_edit",
            ToolName::ImageComposite => "image_composite",
            ToolName::ImageAnnotate => "image_annotate",
            ToolName::ImageBatch => "image_batch",
            ToolName::SvgToPng => "svg_to_png",
            ToolName::ImageUnderstand => "image_understand",
        }
    }

    /// Return the lazy-loading group this tool belongs to.
    pub fn group(&self) -> ToolGroup {
        match self {
            ToolName::ReadFile
            | ToolName::WriteFile
            | ToolName::ReplaceInFile
            | ToolName::SearchFiles
            | ToolName::ListFiles
            | ToolName::ReadBlob
            | ToolName::EnableToolset => ToolGroup::Core,

            ToolName::CodeOutline
            | ToolName::RepoMap
            | ToolName::ApplyDiff
            | ToolName::ListDiff
            | ToolName::GetFileDiff
            | ToolName::ExecuteCommand
            | ToolName::Compile
            | ToolName::RunTests
            | ToolName::CreateProject => ToolGroup::Code,

            ToolName::DocInspect
            | ToolName::DocRead
            | ToolName::DocCreate
            | ToolName::DocPatch
            | ToolName::PdfMerge
            | ToolName::PdfSplit => ToolGroup::Document,

            ToolName::ImageInspect
            | ToolName::ImageEdit
            | ToolName::ImageComposite
            | ToolName::ImageAnnotate
            | ToolName::ImageBatch
            | ToolName::SvgToPng
            | ToolName::ImageUnderstand => ToolGroup::Image,
        }
    }
}

impl FromStr for ToolName {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "read_file" => Ok(ToolName::ReadFile),
            "write_file" => Ok(ToolName::WriteFile),
            "replace_in_file" => Ok(ToolName::ReplaceInFile),
            "search_files" => Ok(ToolName::SearchFiles),
            "list_files" => Ok(ToolName::ListFiles),
            "read_blob" => Ok(ToolName::ReadBlob),
            "enable_toolset" => Ok(ToolName::EnableToolset),
            "code_outline" => Ok(ToolName::CodeOutline),
            "repo_map" => Ok(ToolName::RepoMap),
            "apply_diff" => Ok(ToolName::ApplyDiff),
            "list_diff" => Ok(ToolName::ListDiff),
            "get_file_diff" => Ok(ToolName::GetFileDiff),
            "execute_command" => Ok(ToolName::ExecuteCommand),
            "compile" => Ok(ToolName::Compile),
            "run_tests" => Ok(ToolName::RunTests),
            "create_project" => Ok(ToolName::CreateProject),
            "doc_inspect" => Ok(ToolName::DocInspect),
            "doc_read" => Ok(ToolName::DocRead),
            "doc_create" => Ok(ToolName::DocCreate),
            "doc_patch" => Ok(ToolName::DocPatch),
            "pdf_merge" => Ok(ToolName::PdfMerge),
            "pdf_split" => Ok(ToolName::PdfSplit),
            "image_inspect" => Ok(ToolName::ImageInspect),
            "image_edit" => Ok(ToolName::ImageEdit),
            "image_composite" => Ok(ToolName::ImageComposite),
            "image_annotate" => Ok(ToolName::ImageAnnotate),
            "image_batch" => Ok(ToolName::ImageBatch),
            "svg_to_png" => Ok(ToolName::SvgToPng),
            "image_understand" => Ok(ToolName::ImageUnderstand),
            other => Err(format!("Unknown tool: {}", other)),
        }
    }
}
