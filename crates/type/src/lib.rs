//! Typefaces: reading them, setting text in them and drawing their letters. All of it is ours; what the system has
//! is only the files.

pub mod cff;
pub mod colour;
mod face;
pub mod file;
pub mod fit;
pub mod glyf;
pub mod ink;
pub mod letters;
pub mod outline;
pub mod set;
pub mod signs;
pub mod system;

pub use face::{Face, Measures};
