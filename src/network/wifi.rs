use crate::privilege;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

/// A single saved Wi-Fi connection profile, normalized from `nmcli`.
///
/// Secret material is only ever kept in memory (or inside the encrypted PBAR
/// payload); it is never written to an unprotected file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkRecord {
    /// NetworkManager connection id (`connection.id`).
    pub name: String,
    /// Connection UUID, preserved so re-imports do not duplicate profiles.
    pub uuid: Option<String>,
    /// Wi-Fi SSID (`802-11-wireless.ssid`).
    pub ssid: String,
    /// Key management: `wpa-psk`, `wpa-eap`, `none`, ...
    pub security_type: String,
    /// Pre-shared key, present only when NetworkManager stored it system-wide.
    pub psk: Option<String>,
    /// Whether the connection should autoconnect on the new machine.
    pub autoconnect: bool,
    /// Relative autoconnect priority, lower connects first.
    pub autoconnect_priority: Option<i32>,
    /// Enterprise (802.1X) EAP method, e.g. `peap`, `ttls`.
    pub eap: Option<String>,
    /// 802.1X identity.
    pub identity: Option<String>,
    /// 802.1X password (agent-owned secrets are not captured).
    pub password: Option<String>,
    /// 802.1X phase2 authentication, e.g. `mschapv2`.
    pub phase2_auth: Option<String>,
    /// Certificate path reference for certificate based enterprise networks.
    pub ca_cert_path: Option<String>,
}

/// Marker emitted between profile dumps by the single elevated export pass.
const PROFILE_SEPARATOR: &str = "===PBAR-WIFI-PROFILE===";

/// Exports all saved Wi-Fi networks into normalized records.
///
/// Every profile is collected by a *single* elevated command, so the user
/// authenticates only once no matter how many networks are saved. Reading the
/// profiles one `pkexec` call at a time would otherwise pop a password prompt
/// per network; PolicyKit treats that rapid-fire repetition as brute force
/// and answers with a temporary lockout.
pub fn export_networks() -> io::Result<Vec<NetworkRecord>> {
    let script = format!(
        r#"set -euo pipefail
export LC_ALL=C
nmcli -t -f UUID,TYPE connection show | while IFS=: read -r uuid type; do
    case "$type" in
        wifi|802-11-wireless)
            nmcli -s connection show uuid "$uuid"
            printf '\n{sep}\n'
            ;;
    esac
done"#,
        sep = PROFILE_SEPARATOR
    );

    let output = privilege::run_privileged("/usr/bin/bash", &["-c", &script])?;
    if !output.status.success() {
        return Err(io::Error::new(
            io::ErrorKind::Other,
            format!(
                "failed to read saved Wi-Fi networks: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ),
        ));
    }

    parse_export_output(&String::from_utf8_lossy(&output.stdout))
}

/// Splits the marker-delimited output of the elevated export script into
/// normalized records.
fn parse_export_output(raw: &str) -> io::Result<Vec<NetworkRecord>> {
    let separator = format!("\n{}\n", PROFILE_SEPARATOR);
    let mut records = Vec::new();
    for block in raw.split(&separator) {
        let block = block.trim();
        if block.is_empty() {
            continue;
        }
        match parse_profile(block) {
            Some(record) => records.push(record),
            None => return Err(io::Error::other("A saved Wi-Fi profile could not be read")),
        }
    }
    Ok(records)
}

/// Parses `nmcli -s connection show <name>` output into a [`NetworkRecord`].
///
/// Returns `None` for profiles that are not Wi-Fi or whose SSID cannot be
/// determined.
pub fn parse_profile(raw: &str) -> Option<NetworkRecord> {
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in raw.lines() {
        if let Some((key, value)) = line.split_once(':') {
            fields.push((key.trim().to_string(), value.trim().to_string()));
        }
    }

    let get = |k: &str| -> Option<String> {
        fields
            .iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.clone())
    };

    let ssid = get("802-11-wireless.ssid")?;
    let security_type =
        get("802-11-wireless-security.key-mgmt").unwrap_or_else(|| "none".to_string());

    // `psk-flags` / `password-flags` of 0 mean the secret is stored in the
    // system keyfile and readable; anything else means it is agent-owned and
    // not capturable.
    let psk = match get("802-11-wireless-security.psk-flags").as_deref() {
        Some("0") | None => get("802-11-wireless-security.psk"),
        _ => None,
    };

    let password = match get("802-1x.password-flags").as_deref() {
        Some("0") | None => get("802-1x.password"),
        _ => None,
    };

    Some(NetworkRecord {
        name: get("connection.id").unwrap_or_else(|| ssid.clone()),
        uuid: get("connection.uuid"),
        ssid,
        security_type,
        psk,
        autoconnect: get("connection.autoconnect").as_deref() == Some("yes"),
        autoconnect_priority: get("connection.autoconnect-priority").and_then(|v| v.parse().ok()),
        eap: get("802-1x.eap"),
        identity: get("802-1x.identity"),
        password,
        phase2_auth: get("802-1x.phase2-auth"),
        ca_cert_path: get("802-1x.ca-cert"),
    })
}

/// Renders a NetworkManager keyfile for a [`NetworkRecord`].
fn keyfile_value(value: &str) -> String {
    value
        .replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
        .replace(' ', "\\s")
}

fn render_keyfile(record: &NetworkRecord) -> String {
    let mut out = String::new();

    out.push_str("[connection]\n");
    out.push_str(&format!("id={}\n", keyfile_value(&record.name)));
    if let Some(uuid) = &record.uuid {
        out.push_str(&format!("uuid={}\n", keyfile_value(&uuid)));
    }
    out.push_str("type=wifi\n");
    out.push_str(&format!(
        "autoconnect={}\n",
        if record.autoconnect { "true" } else { "false" }
    ));
    if let Some(prio) = record.autoconnect_priority {
        out.push_str(&format!("autoconnect-priority={}\n", prio));
    }
    out.push('\n');

    out.push_str("[wifi]\n");
    out.push_str(&format!("ssid={}\n", keyfile_value(&record.ssid)));
    out.push_str("mode=infrastructure\n");
    out.push('\n');

    if record.security_type != "none" {
        out.push_str("[wifi-security]\n");
        out.push_str(&format!(
            "key-mgmt={}\n",
            keyfile_value(&record.security_type)
        ));
        if let Some(psk) = &record.psk {
            out.push_str(&format!("psk={}\n", keyfile_value(&psk)));
        }
        out.push('\n');
    }

    if record.eap.is_some() {
        out.push_str("[802-1x]\n");
        if let Some(eap) = &record.eap {
            out.push_str(&format!("eap={}\n", keyfile_value(&eap)));
        }
        if let Some(identity) = &record.identity {
            out.push_str(&format!("identity={}\n", keyfile_value(&identity)));
        }
        if let Some(password) = &record.password {
            out.push_str(&format!("password={}\n", keyfile_value(&password)));
        }
        if let Some(ca) = &record.ca_cert_path {
            out.push_str(&format!("ca-cert={}\n", keyfile_value(&ca)));
        }
        if let Some(phase2) = &record.phase2_auth {
            out.push_str(&format!("phase2-auth={}\n", keyfile_value(&phase2)));
        }
    }

    out
}

/// Imports saved Wi-Fi networks into NetworkManager on the new machine.
///
/// Every profile is rendered into a keyfile, written to a private 0600 temp
/// directory, and imported by a *single* elevated command, so the user
/// authenticates only once regardless of how many networks are saved. The
/// temporary directory is removed after import. Installed keyfiles remain
/// in NetworkManager's system connections folder with mode 0600.
pub fn import_networks(records: &[NetworkRecord]) -> io::Result<usize> {
    if records.is_empty() {
        return Ok(0);
    }

    let workspace = crate::utils::private_workspace("parch-wifi-")?;
    for (index, record) in records.iter().enumerate() {
        let path = workspace.path().join(format!("{index}.nmconnection"));
        write_private_file(&path, render_keyfile(record).as_bytes())?;
    }

    // NetworkManager loads root-owned keyfiles from its system connections folder.
    let script = r#"set -eu
cd "$1"
for source in ./*.nmconnection; do
    [ -f "$source" ] || exit 1
    staged=$(mktemp /etc/NetworkManager/system-connections/parch-XXXXXXXX.nmconnection)
    if ! install -m 600 -- "$source" "$staged" || ! nmcli connection load "$staged"; then
        rm -f -- "$staged"
        exit 1
    fi
done"#;
    let directory = workspace
        .path()
        .to_str()
        .ok_or_else(|| io::Error::other("Invalid Wi-Fi workspace path"))?;
    let output =
        privilege::run_privileged("/usr/bin/bash", &["-c", script, "parch-wifi", directory])?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "Wi-Fi import failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(records.len())
}

/// Imports networks from a `wifib/networks.json` file.
pub fn import_networks_from_file(path: &std::path::Path) -> io::Result<usize> {
    let data = fs::read(path)?;
    let records: Vec<NetworkRecord> = serde_json::from_slice(&data)?;
    import_networks(&records)
}

fn write_private_file(path: &PathBuf, contents: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(contents)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_profile() -> String {
        r#"connection.id:                 HomeWifi
connection.uuid:                7a1c2d3e-4f5a-6b7c-8d9e-0f1a2b3c4d5e
connection.type:                802-11-wireless
connection.autoconnect:         yes
connection.autoconnect-priority: -999
802-11-wireless.ssid:           HomeWifi
802-11-wireless-security.key-mgmt: wpa-psk
802-11-wireless-security.psk:   correct-horse-battery-staple
802-11-wireless-security.psk-flags: 0
"#
        .to_string()
    }

    #[test]
    fn parses_wpa_psk_profile() {
        let record = parse_profile(&sample_profile()).expect("parse profile");
        assert_eq!(record.name, "HomeWifi");
        assert_eq!(record.ssid, "HomeWifi");
        assert_eq!(record.security_type, "wpa-psk");
        assert_eq!(record.psk.as_deref(), Some("correct-horse-battery-staple"));
        assert!(record.autoconnect);
        assert_eq!(record.autoconnect_priority, Some(-999));
        assert_eq!(
            record.uuid.as_deref(),
            Some("7a1c2d3e-4f5a-6b7c-8d9e-0f1a2b3c4d5e")
        );
        assert_eq!(record.eap, None);
    }

    #[test]
    fn skips_agent_owned_secrets() {
        let raw = sample_profile().replace("psk-flags: 0", "psk-flags: 1");
        let record = parse_profile(&raw).expect("parse profile");
        assert_eq!(record.psk, None, "agent-owned PSK must not be captured");
    }

    #[test]
    fn renders_keyfile_roundtrip() {
        let record = parse_profile(&sample_profile()).expect("parse profile");
        let keyfile = render_keyfile(&record);
        assert!(keyfile.contains("id=HomeWifi"));
        assert!(keyfile.contains("type=wifi"));
        assert!(keyfile.contains("ssid=HomeWifi"));
        assert!(keyfile.contains("key-mgmt=wpa-psk"));
        assert!(keyfile.contains("psk=correct-horse-battery-staple"));
        assert!(keyfile.contains("autoconnect=true"));
        assert!(keyfile.contains("autoconnect-priority=-999"));
    }

    #[test]
    fn open_network_has_no_security_section() {
        let raw = sample_profile().replace(
            "802-11-wireless-security.key-mgmt: wpa-psk",
            "802-11-wireless-security.key-mgmt: none",
        );
        let record = parse_profile(&raw).expect("parse profile");
        let keyfile = render_keyfile(&record);
        assert!(!keyfile.contains("psk="));
    }

    #[test]
    fn parses_marker_separated_export() {
        let mut raw = sample_profile();
        raw.push_str(&format!("\n{}\n", PROFILE_SEPARATOR));
        raw.push_str(
            r#"connection.id:                 OfficeEAP
connection.uuid:                0f1a2b3c-4d5e-6f7a-8b9c-0d1e2f3a4b5c
connection.type:                802-11-wireless
connection.autoconnect:         no
802-11-wireless.ssid:           OfficeEAP
802-11-wireless-security.key-mgmt: wpa-eap
802-1x.eap:                     peap
802-1x.identity:                user@office
802-1x.password:                secret-eap
802-1x.password-flags:          0
"#,
        );
        raw.push_str(&format!("\n{}\n", PROFILE_SEPARATOR));

        let records = parse_export_output(&raw).unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].ssid, "HomeWifi");
        assert_eq!(records[1].ssid, "OfficeEAP");
        assert_eq!(records[1].eap.as_deref(), Some("peap"));
        assert_eq!(records[1].identity.as_deref(), Some("user@office"));
        assert!(!records[1].autoconnect);
    }
}
