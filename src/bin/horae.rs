//! horae — the command line. `horae daemon` (`start`, `stop`, `restart`,
//! `status`, `run`) manages `horaed`. `horae query '<id>'` runs a stored query
//! and `horae sparql "<text>"` runs SPARQL you type, both against the calling
//! soul's queue.

use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};

fn daemon_binary() -> Result<PathBuf, String> {
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    Ok(me.with_file_name("horaed"))
}

fn running_pid() -> Option<u32> {
    let pid: u32 = fs::read_to_string(horae::pid_file()).ok()?.trim().parse().ok()?;
    let alive = Command::new("kill").args(["-0", &pid.to_string()])
        .stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false);
    alive.then_some(pid)
}

fn run_foreground() -> Result<(), String> {
    use std::os::unix::process::CommandExt;
    let pid_file = horae::pid_file();
    if let Some(dir) = pid_file.parent() {
        let _ = fs::create_dir_all(dir);
    }
    let _ = fs::write(&pid_file, std::process::id().to_string());
    let daemon = daemon_binary()?;
    let err = Command::new(&daemon).exec();
    Err(format!("could not exec {}: {err}", daemon.display()))
}

fn start() -> Result<(), String> {
    if let Some(pid) = running_pid() {
        println!("horaed already running (pid {pid})");
        return Ok(());
    }
    for file in [horae::pid_file(), horae::log_file()] {
        if let Some(dir) = file.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
    }
    let log = fs::OpenOptions::new().create(true).append(true)
        .open(horae::log_file()).map_err(|e| e.to_string())?;
    let daemon = daemon_binary()?;
    let child = Command::new(&daemon)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", daemon.display()))?;
    fs::write(horae::pid_file(), child.id().to_string()).map_err(|e| e.to_string())?;
    println!("horaed started (pid {}), log at {}", child.id(), horae::log_file().display());
    Ok(())
}

fn stop() -> Result<(), String> {
    let Some(pid) = running_pid() else {
        println!("horaed is not running");
        let _ = fs::remove_file(horae::pid_file());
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
    let _ = fs::remove_file(horae::pid_file());
    println!("horaed stopped (pid {pid})");
    Ok(())
}

fn restart() -> Result<(), String> {
    stop()?;
    start()
}

fn status(args: &[String]) -> Result<(), String> {
    let mut json = false;
    for a in args {
        if a == "--json" {
            json = true;
        } else {
            return Err(format!("unknown option {a:?}; usage: horae status [--json]"));
        }
    }
    let pid = running_pid();
    let base = horaed_url();
    let url = format!("{}/horae/health", base.trim_end_matches('/'));
    let http = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let resp = match http.get(&url).send() {
        Ok(r) => r,
        Err(e) => return match pid {
            Some(p) => Err(format!("horaed is running (pid {p}), no health answer at {url}: {e}")),
            None => Err(format!("horaed is not running (no answer at {url})")),
        },
    };
    let code = resp.status();
    let body = resp.text().map_err(|e| e.to_string())?;
    if !code.is_success() {
        return match pid {
            Some(p) => Err(format!("horaed (pid {p}) answered {code} at {url}")),
            None => Err(format!("horaed answered {code} at {url}")),
        };
    }
    let v: serde_json::Value = serde_json::from_str(&body)
        .map_err(|e| format!("health answer at {url} is not JSON: {e}"))?;
    if v.get("ok") == Some(&serde_json::Value::Bool(false)) {
        return Err(format!("horaed reported unhealthy at {url}: {body}"));
    }
    if json {
        print!("{body}");
        if !body.ends_with('\n') { println!(); }
        return Ok(());
    }
    let who = match pid {
        Some(p) => format!("horaed running (pid {p})"),
        None => "horaed running".to_string(),
    };
    let ver = v["version"].as_str().unwrap_or("?");
    let mode = v["authMode"].as_str().unwrap_or("unknown");
    let would_refuse = v["wouldRefuse"].as_u64().unwrap_or(0);
    let stores = v["stores"].as_array().map(|a| a.len()).unwrap_or(0);
    let img_q = v["images"]["queued"].as_u64().unwrap_or(0);
    let clip_q = v["clips"]["queued"].as_u64().unwrap_or(0);
    let mut summary = format!(
        "{who} at {base} — v{ver}, auth {mode} (wouldRefuse {would_refuse}), stores {stores}, images queued {img_q}, clips queued {clip_q}"
    );
    if let Some(secs) = v["oldestWaitingSecs"].as_i64() {
        summary.push_str(&format!(", oldest waiting {secs}s"));
    }
    println!("{summary}");
    Ok(())
}

fn daemon(args: &[String]) -> Result<(), String> {
    let sub = args.first().map(String::as_str).unwrap_or_default();
    let rest = args.get(1..).unwrap_or(&[]);
    match sub {
        "run" => run_foreground(),
        "start" => start(),
        "stop" => stop(),
        "restart" => restart(),
        "status" => status(rest),
        "help" | "--help" | "-h" => { print!("{HELP}"); Ok(()) }
        _ => { eprint!("{HELP}"); std::process::exit(2) }
    }
}

const HELP: &str = "\
horae: Horae's command line.

  query '<id>' runs a stored query: a Query document saved in your soul or
  delivered by a kit. sparql \"<text>\" runs SPARQL you type.
  The id is the query's own, brackets included: '<soul/Query/recent>'.

usage:
  horae daemon run                            run horaed in the foreground
  horae daemon start | horae start            start horaed in the background
  horae daemon stop | horae stop              stop horaed
  horae daemon restart | horae restart        restart horaed
  horae daemon status [--json] | horae status [--json]
                                              check running pid and /horae/health
  horae query                                 list your stored queries (id, service, title)
  horae query '<id>' [name=value ...] [--json]
                                              run a stored horae query against your queue
  horae sparql \"<sparql text>\" [--json]       run SPARQL text against your queue (- reads standard input)

Both run against the queue of the soul you are standing in (.lex/repo.yml).
Horae runs only queries whose service is horae; any other is refused and
names the command that runs it. --json prints W3C SPARQL JSON results.
";

/// The calling soul's store, {squad}/{username}, from the nearest .lex/repo.yml.
fn store() -> Result<(String, String), String> {
    let mut dir = std::env::current_dir().map_err(|e| e.to_string())?;
    loop {
        let f = dir.join(".lex/repo.yml");
        if let Ok(text) = fs::read_to_string(&f) {
            let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(&format!("{k}:")))
                .map(|v| v.trim().trim_matches(|c| c == '"' || c == '\'').to_string()).filter(|v| !v.is_empty());
            return match (field("squad"), field("username")) {
                (Some(o), Some(s)) => Ok((o, s)),
                _ => Err(format!("{} names no squad and username, so there is no queue to ask", f.display())),
            };
        }
        if !dir.pop() { return Err("not inside a soul: no .lex/repo.yml here or above".into()); }
    }
}

/// HORAE_TOKEN, else `git lex identity token`, as Syrinx's command line does.
fn token() -> Option<String> {
    if let Ok(t) = std::env::var("HORAE_TOKEN") {
        return Some(t.trim().to_string()).filter(|t| !t.is_empty());
    }
    let out = Command::new("git").args(["lex", "identity", "token"]).stderr(Stdio::null()).output().ok()?;
    if !out.status.success() { return None; }
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string()).filter(|t| !t.is_empty())
}

fn client() -> Result<reqwest::blocking::Client, String> {
    reqwest::blocking::Client::builder().timeout(std::time::Duration::from_secs(60)).build().map_err(|e| e.to_string())
}

fn authed(r: reqwest::blocking::RequestBuilder, token: &Option<String>) -> reqwest::blocking::RequestBuilder {
    match token { Some(t) => r.header("authorization", format!("Bearer {t}")), None => r }
}

fn horaed_url() -> String {
    let port = horae::config::load().map(|c| c.port).unwrap_or_else(|_| horae::config::Config::default().port);
    std::env::var("HORAED_URL").unwrap_or_else(|_| format!("http://127.0.0.1:{port}"))
}

fn gitlexd_url() -> String {
    std::env::var("GITLEXD_URL").unwrap_or_else(|_| horae::config::gitlexd_url_for_paths(&horae::paths()))
}

/// SPARQL text, not an id: an id is one word.
fn looks_like_sparql(s: &str) -> bool {
    let t = s.trim();
    t.chars().any(char::is_whitespace) || t.contains('{') || t.contains('?')
}

/// One term of a SPARQL JSON result, as N-Triples writes it (Syrinx's form).
fn term(v: &serde_json::Value) -> String {
    let value = v["value"].as_str().unwrap_or("");
    match v["type"].as_str() {
        Some("uri") => format!("<{value}>"),
        Some("bnode") => format!("_:{value}"),
        _ => {
            let text = value.replace('\\', "\\\\").replace('"', "\\\"").replace('\n', "\\n").replace('\r', "\\r").replace('\t', "\\t");
            match (v["xml:lang"].as_str(), v["datatype"].as_str()) {
                (Some(l), _) => format!("\"{text}\"@{l}"),
                (None, Some(d)) => format!("\"{text}\"^^<{d}>"),
                _ => format!("\"{text}\""),
            }
        }
    }
}

/// Ask horaed, then print: a table of N-Triples terms, true or false, or
/// N-Triples; --json prints the results document as it came.
fn run_sparql(text: &str, json: bool) -> Result<(), String> {
    let (org, st) = store()?;
    let url = format!("{}/horae/{org}/{st}/sparql", horaed_url());
    let resp = authed(client()?.post(&url).header("content-type", "application/sparql-query").body(text.to_string()), &token())
        .send().map_err(|e| format!("no answer from horaed at {url}: {e}. Is it running? (horae start)"))?;
    let code = resp.status();
    let kind = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let body = resp.text().map_err(|e| e.to_string())?;
    if !code.is_success() {
        let why = serde_json::from_str::<serde_json::Value>(&body).ok()
            .and_then(|v| v["error"].as_str().map(String::from)).unwrap_or(body);
        return Err(format!("horaed refused ({code}): {why}"));
    }
    if kind.starts_with("application/n-triples") || json {
        print!("{body}");
        if json && !body.ends_with('\n') { println!(); }
        return Ok(());
    }
    let r: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("horaed's answer is not JSON: {e}"))?;
    if let Some(b) = r["boolean"].as_bool() { println!("{b}"); return Ok(()); }
    let vars: Vec<&str> = r["head"]["vars"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
    println!("{}", vars.iter().map(|v| format!("?{v}")).collect::<Vec<_>>().join("\t"));
    for row in r["results"]["bindings"].as_array().into_iter().flatten() {
        println!("{}", vars.iter().map(|v| row.get(*v).map(term).unwrap_or_default()).collect::<Vec<_>>().join("\t"));
    }
    Ok(())
}

fn sparql(args: &[String]) -> Result<(), String> {
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<&String> = args.iter().filter(|a| *a != "--json").collect();
    let [text] = rest.as_slice() else {
        return Err("expected one SPARQL text: horae sparql \"<sparql text>\". Put it in one pair of quotes, or - to read standard input.".into());
    };
    let text = if text.as_str() == "-" { std::io::read_to_string(std::io::stdin()).map_err(|e| e.to_string())? } else { text.to_string() };
    run_sparql(&text, json)
}

/// gitlexd's refusal, in its own words.
fn gitlexd_error(code: reqwest::StatusCode, body: &str) -> String {
    let why = serde_json::from_str::<serde_json::Value>(body).ok()
        .and_then(|v| v["error"].as_str().map(String::from)).unwrap_or_else(|| body.trim().to_string());
    if why.is_empty() && code == reqwest::StatusCode::NOT_FOUND {
        return "gitlexd has no stored-query route yet (POST /git-lex/{org}/{store}/query); it needs a newer gitlexd".into();
    }
    format!("gitlexd refused ({code}): {}", if why.is_empty() { "no reason given" } else { &why })
}

fn query(args: &[String]) -> Result<(), String> {
    let json = args.iter().any(|a| a == "--json");
    let rest: Vec<&String> = args.iter().filter(|a| *a != "--json").collect();
    let (org, st) = store()?;
    let token = token();
    let Some((id, params)) = rest.split_first() else {
        // No id: list the caller's stored queries.
        let url = format!("{}/git-lex/{org}/{st}/query", gitlexd_url());
        let resp = authed(client()?.get(&url), &token).send().map_err(|e| format!("no answer from gitlexd at {url}: {e}"))?;
        let code = resp.status();
        let body = resp.text().map_err(|e| e.to_string())?;
        if !code.is_success() { return Err(gitlexd_error(code, &body)); }
        let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("gitlexd's list is not JSON: {e}"))?;
        if json { println!("{v}"); return Ok(()); }
        let list = v.get("queries").unwrap_or(&v);
        for q in list.as_array().into_iter().flatten() {
            println!("{}\t{}\t{}", q["id"].as_str().unwrap_or("?"), q["service"].as_str().unwrap_or("(no service)"), q["title"].as_str().unwrap_or(""));
        }
        return Ok(());
    };
    if looks_like_sparql(id) {
        return Err("That is SPARQL text. `query` runs a stored query by its id; run text with `horae sparql`.".into());
    }
    let mut bound = serde_json::Map::new();
    for p in params {
        let Some((k, v)) = p.split_once('=') else {
            return Err(format!("{p:?} is not a parameter: write name=value"));
        };
        bound.insert(k.to_string(), v.into());
    }
    // Bare names are refused by gitlexd, in words that say how to write the id.
    let url = format!("{}/git-lex/{org}/{st}/query", gitlexd_url());
    let resp = authed(client()?.post(&url).json(&serde_json::json!({ "id": id, "params": bound })), &token)
        .send().map_err(|e| format!("no answer from gitlexd at {url}: {e}"))?;
    let code = resp.status();
    let body = resp.text().map_err(|e| e.to_string())?;
    if !code.is_success() { return Err(gitlexd_error(code, &body)); }
    let q: serde_json::Value = serde_json::from_str(&body).map_err(|e| format!("gitlexd's answer is not JSON: {e}"))?;
    let service = q["service"].as_str().unwrap_or("");
    if service.is_empty() {
        return Err("This query has no service. Add `soul.Query.service: \"horae\"` (or the service it is for) to its frontmatter.".into());
    }
    if service != "horae" {
        return Err(format!("This query runs against {service}. Horae runs only horae queries.\nRun it with: syrinx query '{id}'"));
    }
    let text = q["sparql"].as_str().filter(|t| !t.trim().is_empty()).ok_or("gitlexd sent no sparql for this query")?;
    run_sparql(text, json)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().cloned().unwrap_or_default();
    let rest = args.get(1..).unwrap_or(&[]);
    let result = match cmd.as_str() {
        "start" => start(),
        "stop" => stop(),
        "restart" => restart(),
        "status" => status(rest),
        "daemon" => daemon(rest),
        "query" => query(rest),
        "sparql" => sparql(rest),
        "help" | "--help" | "-h" => { print!("{HELP}"); return }
        _ => { eprint!("{HELP}"); std::process::exit(2) }
    };
    if let Err(e) = result { eprintln!("horae: {e}"); std::process::exit(1) }
}
