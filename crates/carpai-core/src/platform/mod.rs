pub mod error;
pub mod platform_info;
pub mod traits;
pub mod types;
pub mod util;

pub use error::{AuthFailureReason, CarpAiError, Result};
pub use platform_info::{is_process_running, raise_nofile_limit_best_effort, symlink_or_copy};
pub use types::{ApiErrorDetail, ApiResponse, Organization, SessionContext, User, UserRole};
pub use util::{format_error_chain, http_error_body};
