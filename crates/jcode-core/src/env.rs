//! jcode's environment access. See [`jcode_env`]: mutations go to an
//! in-process overlay rather than the real (unsafe to mutate) process env.
pub use jcode_env::*;
