mod code_pages;
pub(crate) use code_pages::{GetACP, GetOEMCP};

mod processor_groups;
pub(crate) use processor_groups::{
    GetActiveProcessorGroupCount, GetMaximumProcessorGroupCount, GetNumaHighestNodeNumber,
    logical_processors,
};

mod thread_ui_language;
pub(crate) use thread_ui_language::{GetThreadUILanguage, SetThreadUILanguage};

pub(crate) mod multimedia_timer;

pub(crate) use multimedia_timer::{timeGetDevCaps, timeGetTime};
