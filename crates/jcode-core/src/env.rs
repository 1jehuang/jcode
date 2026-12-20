//! jcode's environment access. See [`jcode_env`]: mutations go to an
//! in-process overlay rather than the real (unsafe to mutate) process env.
pub use jcode_env::{
    EnvVarGuard, apply, apply_tokio, cache_dir, command, config_dir, data_dir, home_dir,
    overlay_entries, remove_var, set_var, tokio_command, var, var_os, vars, vars_os,
};
