use crate::model::FirewallStatus;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

pub const FIREWALL_RULE_NAME: &str = "EntornoVirtualArchivos";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Builds the exact `netsh` argument string for allowing inbound TCP traffic to this app.
pub fn build_netsh_add_args(exe_path: &Path, port: u16, include_public: bool) -> String {
    let profile = if include_public {
        "private,domain,public"
    } else {
        "private,domain"
    };
    let exe_str = exe_path.to_string_lossy();
    format!(
        "advfirewall firewall add rule name=\"{FIREWALL_RULE_NAME}\" dir=in action=allow program=\"{exe_str}\" protocol=TCP localport={port} profile={profile} enable=yes"
    )
}

/// Human-readable command shown to the user before requesting UAC elevation.
pub fn display_firewall_command(port: u16, include_public: bool) -> String {
    let exe = std::env::current_exe().unwrap_or_else(|_| "entorno-virtual-archivos.exe".into());
    format!("netsh {}", build_netsh_add_args(&exe, port, include_public))
}

/// Checks if the firewall rule exists for the current executable without requesting admin rights.
pub fn check_firewall_status() -> FirewallStatus {
    let output = Command::new("netsh")
        .args([
            "advfirewall",
            "firewall",
            "show",
            "rule",
            &format!("name={FIREWALL_RULE_NAME}"),
            "verbose",
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output();

    match output {
        Ok(out) if out.status.success() => {
            if let Ok(exe) = std::env::current_exe() {
                let exe_lower = exe.to_string_lossy().to_lowercase();
                let stdout_lower = String::from_utf8_lossy(&out.stdout).to_lowercase();
                if stdout_lower.contains(&exe_lower) {
                    FirewallStatus::Configured
                } else {
                    // Rule exists for a different binary location.
                    FirewallStatus::Missing
                }
            } else {
                FirewallStatus::Configured
            }
        }
        Ok(_) => FirewallStatus::Missing,
        Err(e) => FirewallStatus::Error(format!("No se pudo consultar netsh: {e}")),
    }
}

/// Applies the Windows Firewall rule using UAC elevation (`Verb RunAs`) after user confirmation.
pub fn apply_firewall_rule_elevated(port: u16, include_public: bool) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|e| format!("No se pudo obtener la ruta del ejecutable: {e}"))?;

    let add_args = build_netsh_add_args(&exe, port, include_public);
    let inner_script = format!(
        "netsh advfirewall firewall delete rule name=\"{FIREWALL_RULE_NAME}\" | Out-Null; \
         netsh {add_args}; \
         exit $LASTEXITCODE"
    );
    let encoded_inner = encode_powershell_base64(&inner_script);

    let outer_script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $p = Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {encoded_inner}' -Verb RunAs -Wait -PassThru -WindowStyle Hidden; \
         exit $p.ExitCode"
    );

    let output = Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-WindowStyle",
            "Hidden",
            "-Command",
            &outer_script,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("No se pudo ejecutar PowerShell: {e}"))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            Err("No se aplicó la regla (posiblemente se canceló la ventana de permisos UAC).".to_string())
        } else {
            Err(format!("No se pudo configurar el firewall: {stderr}"))
        }
    }
}

/// Encodes a PowerShell script as UTF-16LE Base64 for `-EncodedCommand`.
fn encode_powershell_base64(script: &str) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = Vec::with_capacity(script.len() * 2);
    for unit in script.encode_utf16() {
        bytes.extend_from_slice(&unit.to_le_bytes());
    }
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{build_netsh_add_args, encode_powershell_base64};
    use std::path::Path;

    #[test]
    fn builds_expected_netsh_args() {
        let args = build_netsh_add_args(Path::new(r"C:\Apps\mi app.exe"), 45890, false);
        assert!(args.contains("localport=45890"));
        assert!(args.contains("profile=private,domain"));
        assert!(args.contains(r#"program="C:\Apps\mi app.exe""#));

        let args_pub = build_netsh_add_args(Path::new(r"C:\Apps\app.exe"), 45890, true);
        assert!(args_pub.contains("profile=private,domain,public"));
    }

    #[test]
    fn encodes_powershell_utf16_base64() {
        assert_eq!(encode_powershell_base64("a"), "YQA=");
    }
}
