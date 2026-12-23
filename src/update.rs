//! Checking GitHub for a newer release and installing it.
//!
//! Uses the curl.exe that ships with Windows 10 and 11, so there is no HTTP client to bundle.

use std::path::PathBuf;
use std::process::Command;

use crate::shell;

const LATEST: &str = "https://api.github.com/repos/Cmdr-duckworthy/Quiver/releases/latest";
const SETUP_ASSET: &str = "QuiverSetup.exe";

#[derive(Clone)]
pub struct Release {
    pub version: String,
    setup_url: String,
    sums_url: Option<String>,
}

fn curl() -> Command {
    let mut c = Command::new("curl");
    shell::quiet(&mut c).args(["-fsSL", "--max-time", "120", "-H", "User-Agent: Quiver"]);
    c
}

fn fetch(url: &str) -> Option<Vec<u8>> {
    let out = curl().arg(url).output().ok()?;
    out.status.success().then_some(out.stdout)
}

/// Returns the latest release when it is newer than this build.
pub fn check() -> Option<Release> {
    let json: serde_json::Value = serde_json::from_slice(&fetch(LATEST)?).ok()?;
    let version = json["tag_name"]
        .as_str()?
        .trim_start_matches('v')
        .to_string();
    if !newer(&version, env!("CARGO_PKG_VERSION")) {
        return None;
    }
    let asset = |name: &str| {
        json["assets"]
            .as_array()?
            .iter()
            .find(|a| a["name"].as_str() == Some(name))
            .and_then(|a| a["browser_download_url"].as_str())
            .map(String::from)
    };
    Some(Release {
        version,
        setup_url: asset(SETUP_ASSET)?,
        sums_url: asset("checksums.txt"),
    })
}

fn parts(v: &str) -> Vec<u64> {
    v.split(['.', '-'])
        .map(|p| p.parse().unwrap_or(0))
        .collect()
}

pub fn newer(candidate: &str, current: &str) -> bool {
    parts(candidate) > parts(current)
}

/// Downloads the installer, checks its hash and starts it. The caller should then close Quiver.
pub fn install(rel: &Release) -> Result<(), String> {
    let dest: PathBuf = std::env::temp_dir().join(format!("QuiverSetup-{}.exe", rel.version));
    let bytes = fetch(&rel.setup_url).ok_or("Couldn't download the update")?;
    if let Some(sums) = rel.sums_url.as_deref().and_then(fetch) {
        let sums = String::from_utf8_lossy(&sums).to_lowercase();
        let hash: String = shell::sha256(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        let expected = sums
            .lines()
            .find(|l| l.ends_with(&SETUP_ASSET.to_lowercase()))
            .and_then(|l| l.split_whitespace().next());
        if expected != Some(hash.as_str()) {
            return Err("The update didn't match its checksum, so it wasn't installed".into());
        }
    }
    std::fs::write(&dest, bytes).map_err(|e| e.to_string())?;
    Command::new(&dest)
        .args([
            "/VERYSILENT",
            "/SUPPRESSMSGBOXES",
            "/NORESTART",
            "/CLOSEAPPLICATIONS",
        ])
        .spawn()
        .map_err(|e| format!("Couldn't start the installer: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_order() {
        assert!(super::newer("0.10.0", "0.9.3"));
        assert!(super::newer("1.0.0", "0.99.0"));
        assert!(!super::newer("0.2.0", "0.2.0"));
    }
}
