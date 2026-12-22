//! Shared pieces of Muru used by several crates: the writing of Muru's own
//! log lines and the times on them, process titles, the names workers go
//! by, files written whole for other processes to read, files opened
//! beneath a root directory, what a listener does when accepting fails, the
//! limit on open files, the request filters, and the compiling and rendering
//! of error page templates.

pub mod accept;
pub mod beneath;
pub mod durations;
pub mod files;
pub mod filters;
pub mod listen;
#[cfg(feature = "log")]
pub mod log;
pub mod mounts;
pub mod open_files;
#[cfg(feature = "pages")]
pub mod pages;
pub mod paths;
pub mod patterns;
pub mod rewrite;
pub mod title;
pub mod worker;
