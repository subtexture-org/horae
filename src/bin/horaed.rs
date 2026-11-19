//! horaed — the Horae daemon. Started and stopped by `horae start` / `horae stop`.

fn main() {
    let index = match horae2::query_index() {
        Ok(index) => index,
        Err(e) => { eprintln!("horaed: {e}"); std::process::exit(1) }
    };
    let (properties, classes) = index.len();
    eprintln!("horaed: query index built: {properties} properties and {classes} classes asked for under other names");
    eprintln!("horaed {} up (pid {}): no work yet; the Python Horae on :1217 is live",
        env!("CARGO_PKG_VERSION"), std::process::id());
    loop {
        std::thread::sleep(std::time::Duration::from_secs(3600));
    }
}
