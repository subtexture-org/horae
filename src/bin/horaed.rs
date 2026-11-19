//! horaed — the Horae daemon. Started and stopped by `horae start` / `horae stop`.

fn main() {
    eprintln!("horaed {} up (pid {}): no work yet; the Python Horae on :1217 is live",
        env!("CARGO_PKG_VERSION"), std::process::id());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
