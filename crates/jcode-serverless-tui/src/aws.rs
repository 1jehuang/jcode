//! EC2 metadata has a different refresh schedule and can be much slower than
//! gateway telemetry. Resolve the region once and never block the status feed.
use super::{Arc, DashboardState, Duration, Mutex, runtime::dashboard_lock};

pub(super) fn start(shared: Arc<Mutex<DashboardState>>) {
    std::thread::spawn(move || {
        let region = region();
        loop {
            let host = fetch(&region);
            dashboard_lock(&shared).aws_host = Some(host);
            std::thread::sleep(Duration::from_secs(15));
        }
    });
}

#[derive(Debug, Clone)]
pub struct AwsHostStatus {
    pub region: String,
    pub state: String,
    pub instance_id: Option<String>,
    pub name: Option<String>,
    pub instance_type: Option<String>,
    pub public_ip: Option<String>,
    pub az: Option<String>,
    pub detail: String,
}

pub(super) fn region() -> String {
    if let Some(region) = ["AWS_REGION", "AWS_DEFAULT_REGION"]
        .into_iter()
        .filter_map(|key| match jcode_env::var(key) {
            Ok(region) => Some(region),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => {
                eprintln!("Ignoring non-Unicode {key} region override");
                None
            }
        })
        .find(|value| !value.trim().is_empty())
    {
        return region;
    }
    let configured_region = jcode_env::command("aws")
        .args(["configure", "get", "region"])
        .output();
    match configured_region {
        Ok(output) if output.status.success() => match String::from_utf8(output.stdout) {
            Ok(region) if !region.trim().is_empty() => region.trim().to_string(),
            Ok(_) => "us-east-1".to_string(),
            Err(error) => {
                eprintln!("invalid AWS region output, using us-east-1: {error}");
                "us-east-1".to_string()
            }
        },
        Ok(output) => {
            eprintln!(
                "AWS region lookup failed ({}), using us-east-1",
                output.status
            );
            "us-east-1".to_string()
        }
        Err(error) => {
            eprintln!("AWS region lookup unavailable, using us-east-1: {error}");
            "us-east-1".to_string()
        }
    }
}

pub(super) fn fetch(region: &str) -> AwsHostStatus {
    let region = region.to_owned();
    let out = match jcode_env::command("aws")
        .env("AWS_PAGER", "")
        .args([
            "ec2",
            "describe-instances",
            "--cli-connect-timeout",
            "5",
            "--cli-read-timeout",
            "10",
            "--region",
            &region,
            "--output",
            "json",
        ])
        .output()
    {
        Ok(o) if o.status.success() => o.stdout,
        Ok(o) => {
            return AwsHostStatus {
                region,
                state: "error".to_string(),
                instance_id: None,
                name: None,
                instance_type: None,
                public_ip: None,
                az: None,
                detail: String::from_utf8_lossy(&o.stderr).trim().to_string(),
            };
        }
        Err(e) => {
            return AwsHostStatus {
                region,
                state: "error".to_string(),
                instance_id: None,
                name: None,
                instance_type: None,
                public_ip: None,
                az: None,
                detail: format!("aws cli error: {e}"),
            };
        }
    };

    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out)
        && let Some(reservations) = v["Reservations"].as_array()
    {
        for res in reservations {
            if let Some(instances) = res["Instances"].as_array() {
                for inst in instances {
                    let mut name = String::new();
                    if let Some(tags) = inst["Tags"].as_array() {
                        for t in tags {
                            if t["Key"].as_str() == Some("Name") {
                                name = t["Value"].as_str().unwrap_or("").to_string();
                            }
                        }
                    }
                    let lower = name.to_ascii_lowercase();
                    if lower.starts_with("runtime-")
                        || lower.contains("serverless")
                        || lower.contains("jcode-runtime")
                    {
                        return AwsHostStatus {
                            region,
                            state: inst["State"]["Name"]
                                .as_str()
                                .unwrap_or("unknown")
                                .to_string(),
                            instance_id: inst["InstanceId"].as_str().map(String::from),
                            name: Some(name),
                            instance_type: inst["InstanceType"].as_str().map(String::from),
                            public_ip: inst["PublicIpAddress"].as_str().map(String::from),
                            az: inst["Placement"]["AvailabilityZone"]
                                .as_str()
                                .map(String::from),
                            detail: "Matched EC2 host".to_string(),
                        };
                    }
                }
            }
        }
    }

    AwsHostStatus {
        region: region.clone(),
        state: "not_provisioned".to_string(),
        instance_id: None,
        name: None,
        instance_type: None,
        public_ip: None,
        az: None,
        detail: format!("No EC2 instance named *serverless* or *jcode-runtime* in {region} yet"),
    }
}
