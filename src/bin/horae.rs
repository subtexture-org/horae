//! horae — the command line. `horae start` brings everything up, `horae stop`
//! takes everything down. No other flags or ceremony.

use std::fs;
use std::process::{Command, Stdio};

fn running_pid() -> Option<u32> {
    let pid: u32 = fs::read_to_string(horae2::pid_file()).ok()?.trim().parse().ok()?;
    let alive = Command::new("kill").args(["-0", &pid.to_string()])
        .stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false);
    alive.then_some(pid)
}

fn start() -> Result<(), String> {
    if let Some(pid) = running_pid() {
        println!("horaed already running (pid {pid})");
        return Ok(());
    }
    fs::create_dir_all(horae2::state_dir()).map_err(|e| e.to_string())?;
    let log = fs::OpenOptions::new().create(true).append(true)
        .open(horae2::log_file()).map_err(|e| e.to_string())?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let daemon = me.with_file_name("horaed");
    let child = Command::new(&daemon)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", daemon.display()))?;
    fs::write(horae2::pid_file(), child.id().to_string()).map_err(|e| e.to_string())?;
    println!("horaed started (pid {}), log at {}", child.id(), horae2::log_file().display());
    Ok(())
}

fn stop() -> Result<(), String> {
    let Some(pid) = running_pid() else {
        println!("horaed is not running");
        let _ = fs::remove_file(horae2::pid_file());
        return Ok(());
    };
    Command::new("kill").arg(pid.to_string()).status().map_err(|e| e.to_string())?;
    for _ in 0..50 {
        if running_pid().is_none() { break; }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    if running_pid().is_some() {
        Command::new("kill").args(["-9", &pid.to_string()]).status().map_err(|e| e.to_string())?;
    }
    let _ = fs::remove_file(horae2::pid_file());
    println!("horaed stopped (pid {pid})");
    Ok(())
}

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    let result = match cmd.as_str() {
        "start" => start(),
        "stop" => stop(),
        _ => { eprintln!("usage: horae start | horae stop"); std::process::exit(2) }
    };
    if let Err(e) = result { eprintln!("horae: {e}"); std::process::exit(1) }
}
