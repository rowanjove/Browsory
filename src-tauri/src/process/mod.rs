pub mod detector;
pub mod jobs;

pub use detector::{is_process_running, running_process_names};
pub use jobs::BackgroundJob;
