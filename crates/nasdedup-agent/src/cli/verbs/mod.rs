//! One module per verb. A verb parses its clap `Args` into an action, runs its
//! controller and renders the effect; the work is in `nasdedup-controller` and
//! below it.

pub mod background;
pub mod compare;
pub mod hub;
pub mod mark;
pub mod recheck;
pub mod scan;
pub mod service;
pub mod show;
