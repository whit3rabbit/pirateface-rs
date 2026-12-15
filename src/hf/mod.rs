//! A minimal Hugging Face client: model info, file URLs, the hub cache layout and resumable downloads.

pub mod cache;
pub mod client;
pub mod fetch;
pub mod ranged;

pub use cache::{Placement, RepoCache};
pub use client::{HfClient, InfoAnswer, ModelInfo, Sibling};
