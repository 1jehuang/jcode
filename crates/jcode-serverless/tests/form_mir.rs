//! Emit the pure production policy as MIR for the hosted Form checker.
use std::process::Command;

#[test]
#[ignore = "run via verification/hosted/check-form.sh"]
fn export_mir() -> std::io::Result<()> {
    let output = Command::new("rustc")
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "--edition=2024",
            "--crate-type=lib",
            "--emit=mir=-",
            "src/isolation.rs",
        ])
        .output()?;
    if !output.status.success() {
        return Err(std::io::Error::other(
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ));
    }
    println!(
        "FORM_BEGIN\n{}\nFORM_END",
        String::from_utf8_lossy(&output.stdout)
    );
    Ok(())
}
