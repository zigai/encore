//! Opinionated Clap CLI companion library for help and error boundaries, version output,
//! terminal mechanics, job-control paging, thin-rule console tables, XDG paths, and
//! `doctor` diagnostics.

pub mod cli;
pub mod doctor;
pub mod pager;
pub mod table;
pub mod term;
pub mod version;
mod width;
pub mod xdg;
