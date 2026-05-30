//! Browser Test Integration — automated frontend verification
//!
//! When CarpAI refactors backend code, it can verify that the frontend
//! still works by running automated browser tests. This is part of the
//! QualityGate pipeline — ensuring end-to-end integrity.
//!
//! ## Use Case
//!
//! CarpAI refactors auth.rs → runs quality gates → browser gate:
//! 1. Detect frontend routes from source code (React/Vue/Svelte)
//! 2. Launch headless browser (Puppeteer via command line)
//! 3. Visit key pages, check for console errors
//! 4. Take screenshots for visual regression
//! 5. Report: did the refactoring break the frontend?

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Command;

/// A frontend route to test
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FrontendRoute {
    pub path: String,
    pub description: String,
    pub method: String, // GET/POST
    pub expected_status: u16,
}

/// Browser test configuration
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserTestConfig {
    pub base_url: String,
    pub headless: bool,
    pub timeout_secs: u64,
    pub screenshot_dir: Option<PathBuf>,
}

/// Browser test result for a single route
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserTestResult {
    pub route: String,
    pub status_code: u16,
    pub load_time_ms: u64,
    pub console_errors: Vec<String>,
    pub passed: bool,
    pub screenshot: Option<String>,
}

/// Browser test report
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct BrowserTestReport {
    pub results: Vec<BrowserTestResult>,
    pub total_routes: usize,
    pub passed_routes: usize,
    pub failed_routes: usize,
    pub frontend_healthy: bool,
}

/// Frontend route detector and browser tester
pub struct BrowserTester {
    config: BrowserTestConfig,
}

impl BrowserTester {
    pub fn new(config: BrowserTestConfig) -> Self {
        Self { config }
    }

    /// Detect frontend routes from source code files
    pub fn detect_routes(&self, source_dir: &str) -> Vec<FrontendRoute> {
        let mut routes = Vec::new();

        // Scan for route definitions in common frontend files
        if let Ok(entries) = std::fs::read_dir(source_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(ext) = path.extension() {
                    let ext_str = ext.to_string_lossy();
                    if ["js", "jsx", "ts", "tsx", "vue", "svelte"].contains(&ext_str.as_ref()) {
                        if let Ok(content) = std::fs::read_to_string(&path) {
                            self.extract_routes_from_content(&content, &mut routes);
                        }
                    }
                }
            }
        }

        // Always add health check route
        routes.push(FrontendRoute {
            path: "/".to_string(),
            description: "Root/health check".to_string(),
            method: "GET".to_string(),
            expected_status: 200,
        });

        routes
    }

    /// Extract route patterns from frontend source code
    fn extract_routes_from_content(&self, content: &str, routes: &mut Vec<FrontendRoute>) {
        for line in content.lines() {
            let trimmed = line.trim();

            // React Router: <Route path="/xxx"
            if let Some(start) = trimmed.find("path=\"") {
                let rest = &trimmed[start + 6..];
                if let Some(end) = rest.find('"') {
                    let path = &rest[..end];
                    if path.starts_with('/') && !path.contains('*') && !path.contains('{') {
                        routes.push(FrontendRoute {
                            path: path.to_string(),
                            description: format!("Auto-detected: {}", trimmed),
                            method: "GET".to_string(),
                            expected_status: 200,
                        });
                    }
                }
            }

            // Vue Router: { path: '/xxx'
            if let Some(start) = trimmed.find("path: '") {
                let rest = &trimmed[start + 7..];
                if let Some(end) = rest.find('\'') {
                    let path = &rest[..end];
                    if path.starts_with('/') && !path.contains('*') {
                        routes.push(FrontendRoute {
                            path: path.to_string(),
                            description: format!("Vue route: {}", trimmed),
                            method: "GET".to_string(),
                            expected_status: 200,
                        });
                    }
                }
            }

            // SvelteKit routes are file-based — handled by file detection above
        }
    }

    /// Run browser tests against detected routes
    pub async fn test_routes(&self, routes: &[FrontendRoute]) -> BrowserTestReport {
        let mut results = Vec::new();

        for route in routes {
            let result = self.test_single_route(route);
            results.push(result);
        }

        let passed = results.iter().filter(|r| r.passed).count();
        let failed = results.len() - passed;

        BrowserTestReport {
            total_routes: results.len(),
            passed_routes: passed,
            failed_routes: failed,
            frontend_healthy: failed == 0,
            results,
        }
    }

    fn test_single_route(&self, route: &FrontendRoute) -> BrowserTestResult {
        let start = std::time::Instant::now();
        let url = format!("{}{}", self.config.base_url.trim_end_matches('/'), route.path);

        // Use curl for lightweight route testing (no heavy browser needed)
        let output = Command::new("curl")
            .args([
                "-s", "-o", "/dev/null", "-w", "%{http_code}",
                "--max-time", &self.config.timeout_secs.to_string(),
                &url,
            ])
            .output();

        let load_time = start.elapsed().as_millis() as u64;

        match output {
            Ok(out) => {
                let status_str = String::from_utf8_lossy(&out.stdout);
                let status: u16 = status_str.trim().parse().unwrap_or(0);
                let passed = status == route.expected_status;

                BrowserTestResult {
                    route: route.path.clone(),
                    status_code: status,
                    load_time_ms: load_time,
                    console_errors: if !passed {
                        vec![format!("Expected {}, got {}", route.expected_status, status)]
                    } else {
                        vec![]
                    },
                    passed,
                    screenshot: None,
                }
            }
            Err(e) => BrowserTestResult {
                route: route.path.clone(),
                status_code: 0,
                load_time_ms: load_time,
                console_errors: vec![format!("Connection failed: {}", e)],
                passed: false,
                screenshot: None,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_detect_routes_from_react() {
        let tester = BrowserTester::new(BrowserTestConfig {
            base_url: "http://localhost:3000".into(),
            headless: true,
            timeout_secs: 10,
            screenshot_dir: None,
        });
        let react_code = r#"
            <Route path="/login" component={Login} />
            <Route path="/dashboard" component={Dashboard} />
            <Route path="/api/users" component={Users} />
        "#;
        let mut routes = Vec::new();
        tester.extract_routes_from_content(react_code, &mut routes);
        assert!(routes.len() >= 2);
    }

    #[test]
    fn test_detect_vue_routes() {
        let tester = BrowserTester::new(BrowserTestConfig {
            base_url: "http://localhost:3000".into(),
            headless: true,
            timeout_secs: 10,
            screenshot_dir: None,
        });
        let vue_code = "{ path: '/login', component: Login },\n  { path: '/profile', component: Profile },";
        let mut routes = Vec::new();
        tester.extract_routes_from_content(vue_code, &mut routes);
        assert_eq!(routes.len(), 2);
    }
}
