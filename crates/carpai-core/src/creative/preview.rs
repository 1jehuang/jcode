//! Creative Code Preview utilities
//!
//! This module provides functions to preview the generated creative code,
//! such as opening HTML files in a browser.

use anyhow::Result;
use std::path::Path;

/// Preview an HTML file in the default browser
pub fn preview_html(file_path: &str) -> Result<()> {
    let path = Path::new(file_path);
    
    if !path.exists() {
        anyhow::bail!("File not found: {}", file_path);
    }
    
    println!("🔗 Opening preview in browser...");
    
    // 不同系统的打开命令
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", file_path])
            .spawn()?;
    }
    
    #[cfg(target_os = "macos")]
    {
        std::process::Command::new("open")
            .arg(file_path)
            .spawn()?;
    }
    
    #[cfg(target_os = "linux")]
    {
        std::process::Command::new("xdg-open")
            .arg(file_path)
            .spawn()?;
    }
    
    Ok(())
}

/// Write content to a temporary HTML file and preview it
pub fn preview_generated_html(content: &str) -> Result<String> {
    use std::fs::File;
    use std::io::Write;
    
    let temp_dir = std::env::temp_dir();
    let timestamp = chrono::Utc::now().timestamp();
    let filename = format!("carpai-creative-{}.html", timestamp);
    let filepath = temp_dir.join(filename);
    
    let mut file = File::create(&filepath)?;
    file.write_all(content.as_bytes())?;
    
    let filepath_str = filepath.to_str()
        .ok_or_else(|| anyhow::anyhow!("Invalid file path"))?;
    
    preview_html(filepath_str)?;
    
    Ok(filepath_str.to_string())
}
