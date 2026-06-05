"""Batch fix: env.rs, process_title.rs, carpai_server feature gate"""
import os

root = r"d:\studying\Codecargo\CarpAI"

# 1. env.rs: provide local stub instead of carpai_core::env
env_path = os.path.join(root, "src", "env.rs")
with open(env_path, 'w', encoding='utf-8') as f:
    f.write("//! Environment utilities stub\npub fn load_env() {}\n")

# 2. process_title.rs: stub out entire module (CLI-specific)
pt_path = os.path.join(root, "src", "process_title.rs")
with open(pt_path, 'w', encoding='utf-8') as f:
    f.write("""//! Process title stub
pub struct Args;
pub fn initial_title(_args: &crate::cli::args::Args) -> String { "carpai".into() }
pub fn set_title(_title: String) {}
""")

# 3. auth/commands.rs: remove bad import
auth_cmd_path = os.path.join(root, "src", "auth", "commands.rs")
if os.path.exists(auth_cmd_path):
    with open(auth_cmd_path, 'r', encoding='utf-8') as f:
        content = f.read()
    content = content.replace("use super::COMMAND_EXISTS_CACHE;", "// use super::COMMAND_EXISTS_CACHE; // stub")
    with open(auth_cmd_path, 'w', encoding='utf-8', newline='') as f:
        f.write(content)

print("Batch 4 complete.")
