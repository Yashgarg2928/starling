//! Run the daemon in the background, started automatically:
//! - macOS: a launchd agent (starts at login, restarted if it dies)
//! - Linux: a systemd user service (with "linger", it also runs at boot without a login: use that on servers)
//! - Windows: a Task Scheduler task (starts at logon, hidden, restarted if it dies)

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::paths::{Paths, home_dir};

pub const LABEL: &str = "dev.starling.daemon";

/// The arguments the service runs: `[--home <dir>] daemon [--log-file <file>]`.
fn daemon_args(paths: &Paths, home_flag: bool, log_file: bool) -> Vec<String> {
    let mut a = Vec::new();
    if home_flag {
        a.push("--home".into());
        a.push(paths.root.display().to_string());
    }
    a.push("daemon".into());
    if log_file {
        a.push("--log-file".into());
        a.push(paths.log().display().to_string());
    }
    a
}

fn run(cmd: &mut Command) -> Result<()> {
    let shown = format!("{cmd:?}");
    let st = cmd.status().with_context(|| format!("running {shown}"))?;
    if !st.success() {
        bail!("{shown} failed ({st})");
    }
    Ok(())
}

pub fn install(paths: &Paths, custom_home: bool, now: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    if cfg!(target_os = "macos") {
        macos_install(paths, &exe, custom_home, now)
    } else if cfg!(windows) {
        windows_install(paths, &exe, custom_home, now)
    } else {
        linux_install(paths, &exe, custom_home, now)
    }
}

pub fn uninstall(paths: &Paths, now: bool) -> Result<()> {
    if cfg!(target_os = "macos") {
        let plist = macos_plist()?;
        if now {
            let _ = run(Command::new("launchctl").arg("unload").arg("-w").arg(&plist));
            std::fs::remove_file(&plist).ok();
            println!("Stopped and removed {}", plist.display());
        } else {
            println!("Stop and remove with:\n  launchctl unload -w {p}\n  rm {p}\n(or run `starling service uninstall --now`)", p = plist.display());
        }
    } else if cfg!(windows) {
        if now {
            run(Command::new("schtasks").args(["/End", "/TN", "Starling"])).ok();
            run(Command::new("schtasks").args(["/Delete", "/TN", "Starling", "/F"]))?;
            println!("Removed the Starling task.");
        } else {
            println!("Stop and remove with:\n  schtasks /End /TN Starling\n  schtasks /Delete /TN Starling /F\n(or run `starling service uninstall --now`)");
        }
        let _ = paths;
    } else {
        let unit = linux_unit()?;
        if now {
            run(Command::new("systemctl").args(["--user", "disable", "--now", "starling"])).ok();
            std::fs::remove_file(&unit).ok();
            run(Command::new("systemctl").args(["--user", "daemon-reload"])).ok();
            println!("Stopped and removed {}", unit.display());
        } else {
            println!(
                "Stop and remove with:\n  systemctl --user disable --now starling\n  rm {}\n  systemctl --user daemon-reload\n(or run `starling service uninstall --now`)",
                unit.display()
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- macOS

fn macos_plist() -> Result<PathBuf> {
    Ok(home_dir()?.join("Library/LaunchAgents").join(format!("{LABEL}.plist")))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn macos_install(paths: &Paths, exe: &Path, custom_home: bool, now: bool) -> Result<()> {
    let plist = macos_plist()?;
    let log = xml_escape(&paths.log().display().to_string());
    let mut args = vec![xml_escape(&exe.display().to_string())];
    args.extend(daemon_args(paths, custom_home, false).iter().map(|a| xml_escape(a)));
    let args: String = args.iter().map(|a| format!("<string>{a}</string>")).collect();
    let body = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key><array>{args}</array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><true/>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
</dict></plist>
"#
    );
    std::fs::create_dir_all(plist.parent().unwrap())?;
    std::fs::write(&plist, body)?;
    println!("Wrote {}", plist.display());
    if now {
        // Already loaded (an update): unload first, so the new binary is what runs.
        let _ = Command::new("launchctl").arg("unload").arg(&plist).output();
        run(Command::new("launchctl").arg("load").arg("-w").arg(&plist))?;
        println!("Started. It will also start at every login. Log: {}", paths.log().display());
    } else {
        println!("Start it now (and at every login) with:\n  launchctl load -w {}\n(or run `starling service install --now`)", plist.display());
    }
    Ok(())
}

// ---------------------------------------------------------------- Linux

fn linux_unit() -> Result<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => home_dir()?.join(".config"),
    };
    Ok(base.join("systemd/user/starling.service"))
}

/// Quote one argument for a systemd ExecStart line.
fn systemd_quote(a: &str) -> String {
    if !a.is_empty() && a.chars().all(|c| c.is_ascii_alphanumeric() || "/._-:@+=,".contains(c)) {
        a.to_string()
    } else {
        format!("\"{}\"", a.replace('\\', "\\\\").replace('"', "\\\"").replace('%', "%%"))
    }
}

fn linux_install(paths: &Paths, exe: &Path, custom_home: bool, now: bool) -> Result<()> {
    let unit = linux_unit()?;
    let mut exec = vec![systemd_quote(&exe.display().to_string())];
    exec.extend(daemon_args(paths, custom_home, false).iter().map(|a| systemd_quote(a)));
    let body = format!(
        "[Unit]\nDescription=Starling agent mesh daemon\nAfter=network-online.target\nWants=network-online.target\n\n\
         [Service]\nExecStart={}\nRestart=always\nRestartSec=5\n\n\
         [Install]\nWantedBy=default.target\n",
        exec.join(" ")
    );
    std::fs::create_dir_all(unit.parent().unwrap())?;
    std::fs::write(&unit, body)?;
    println!("Wrote {}", unit.display());
    let has_systemd = Path::new("/run/systemd/system").exists();
    let user = std::env::var("USER").unwrap_or_else(|_| "$USER".into());
    if !has_systemd {
        println!(
            "\nThis machine isn't running systemd (e.g. WSL or a container). Run the daemon with:\n  nohup {} daemon >> {} 2>&1 &",
            exe.display(),
            paths.log().display()
        );
        return Ok(());
    }
    if now {
        run(Command::new("systemctl").args(["--user", "daemon-reload"]))?;
        run(Command::new("systemctl").args(["--user", "enable", "starling"]))?;
        // restart, not start: after an update the running daemon must pick up the new binary.
        run(Command::new("systemctl").args(["--user", "restart", "starling"]))?;
        println!("Started. Logs: journalctl --user -u starling -f");
    } else {
        println!(
            "Start it now (and at every login) with:\n  systemctl --user daemon-reload\n  systemctl --user enable --now starling\n(or run `starling service install --now`)\nLogs: journalctl --user -u starling -f"
        );
    }
    let lingering = Path::new("/var/lib/systemd/linger").join(&user).exists();
    if !lingering {
        println!(
            "\nOn a server (AWS/VPS), also run this once so Starling keeps running after you log out and starts at boot:\n  sudo loginctl enable-linger {user}"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------- Windows

fn windows_install(paths: &Paths, exe: &Path, custom_home: bool, now: bool) -> Result<()> {
    // conhost --headless runs the console program with no window (Windows 10 1809+ / Server 2019+).
    let quote = |a: &str| if a.contains(' ') { format!("\"{a}\"") } else { a.to_string() };
    let mut args = vec![quote(&exe.display().to_string())];
    args.extend(daemon_args(paths, custom_home, true).iter().map(|a| quote(a)));
    let args = xml_escape(&format!("--headless {}", args.join(" ")));
    let user = std::env::var("USERDOMAIN")
        .ok()
        .zip(std::env::var("USERNAME").ok())
        .map(|(d, u)| format!("{d}\\{u}"))
        .unwrap_or_default();
    let user = xml_escape(&user);
    let workdir = xml_escape(&paths.root.display().to_string());
    let xml = format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo><Description>Starling agent mesh daemon</Description></RegistrationInfo>
  <Triggers><LogonTrigger><Enabled>true</Enabled><UserId>{user}</UserId></LogonTrigger></Triggers>
  <Principals><Principal id="Author"><UserId>{user}</UserId><LogonType>InteractiveToken</LogonType><RunLevel>LeastPrivilege</RunLevel></Principal></Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <IdleSettings><StopOnIdleEnd>false</StopOnIdleEnd><RestartOnIdle>false</RestartOnIdle></IdleSettings>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <RestartOnFailure><Interval>PT1M</Interval><Count>999</Count></RestartOnFailure>
  </Settings>
  <Actions Context="Author">
    <Exec><Command>conhost.exe</Command><Arguments>{args}</Arguments><WorkingDirectory>{workdir}</WorkingDirectory></Exec>
  </Actions>
</Task>
"#
    );
    // Task Scheduler wants UTF-16 LE with a BOM.
    let mut bytes = vec![0xFF, 0xFE];
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    let file = paths.root.join("starling-task.xml");
    std::fs::write(&file, bytes)?;
    println!("Wrote {}", file.display());
    let create = format!("schtasks /Create /TN Starling /XML \"{}\" /F", file.display());
    if now {
        run(Command::new("schtasks").args(["/Create", "/TN", "Starling", "/XML"]).arg(&file).arg("/F"))?;
        // Stop a running daemon first (an update), so the new binary is what runs.
        let _ = Command::new("schtasks").args(["/End", "/TN", "Starling"]).output();
        run(Command::new("schtasks").args(["/Run", "/TN", "Starling"]))?;
        println!("Started. It will also start at every logon. Log: {}", paths.log().display());
    } else {
        println!("Start it at every logon with:\n  {create}\n  schtasks /Run /TN Starling\n(or run `starling service install --now`)");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn systemd_quoting() {
        assert_eq!(systemd_quote("/usr/local/bin/starling"), "/usr/local/bin/starling");
        assert_eq!(systemd_quote("/home/a b/x"), "\"/home/a b/x\"");
        assert_eq!(systemd_quote("50%"), "\"50%%\"");
    }
}
