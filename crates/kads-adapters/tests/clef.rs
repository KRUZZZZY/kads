//! Adapter `clef` against a loopback fake server (std::net, port 0). Nothing leaves 127.0.0.1: the one
//! non-loopback case only builds settings and makes no connection.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use kads_adapters::clef::{check_answers, parse_request};
use kads_adapters::{run, Caps, CancelToken, ClefAdapter, ClefSettings, Outcome, SessionRequest, StopReason};
use kads_core::config::providers::{ClefEndpoint, Provider, CLEF_RETRIES_DEFAULT, CLEF_TIMEOUT_S_DEFAULT};
use kads_core::model::LaneRole;
use serde_json::{json, Map, Value};
use tempfile::TempDir;

/// Every request the fake server received: (request line, body).
type Seen = Arc<Mutex<Vec<(String, String)>>>;

struct Fake {
    port: u16,
    seen: Seen,
}

/// A server on a free loopback port. Each connection gets the next scripted (status, body); after the
/// script runs out it answers 500 so a test that retries too often still ends.
fn serve(replies: Vec<(u16, &'static str)>) -> Fake {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().expect("local addr").port();
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    thread::spawn(move || {
        let mut replies = replies.into_iter();
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let (request_line, body) = read_request(&mut stream);
            log.lock().expect("log").push((request_line, body));
            let (code, text) = replies.next().unwrap_or((500, "no scripted reply left"));
            let reply = format!(
                "HTTP/1.1 {code} Scripted\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
            let _ = stream.write_all(reply.as_bytes());
        }
    });
    Fake { port, seen }
}

fn read_request(stream: &mut TcpStream) -> (String, String) {
    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
    let mut request_line = String::new();
    reader.read_line(&mut request_line).expect("request line");
    let mut length = 0usize;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).expect("header");
        if line == "\r\n" || line.is_empty() {
            break;
        }
        if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().expect("length");
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body).expect("body");
    (request_line.trim_end().to_string(), String::from_utf8(body).expect("utf8 body"))
}

fn adapter(port: u16, retries: u32, check_model: bool) -> ClefAdapter {
    ClefAdapter {
        settings: ClefSettings {
            endpoint: ClefEndpoint { host: "127.0.0.1".into(), port, path: "/v1/systemone".into() },
            retries,
            retry_backoff: Duration::ZERO,
            timeout: Duration::from_secs(5),
            check_model,
            allow_remote: false,
        },
    }
}

fn request(prompt: &str, dir: &TempDir) -> SessionRequest {
    SessionRequest {
        unit: "finding-1".into(),
        lane: "clef".into(),
        role: LaneRole::Fix,
        purpose: "triage".into(),
        model: "clef-flash".into(),
        effort: None,
        prompt: prompt.into(),
        cwd: dir.path().to_path_buf(),
        run_dir: dir.path().join("run"),
        write: false,
        resume: None,
        account: None,
        caps: Caps::default(),
        env: Default::default(),
        command: Vec::new(),
        tools: None,
        extra_args: Vec::new(),
        sandbox_prefix: Vec::new(),
        env_allow: None,
        duet: None,
    }
}

const PROMPT: &str = r#"
  {"state": {"finding": "undo drops a command"},
   "questions": {
     "real": {"type": "score", "criteria": ["Almost certainly not a bug", "Unlikely", "Plausible", "Likely a real bug", "Almost certainly a real bug"], "instructions": "How likely?"},
     "still_present": {"type": "noul", "instructions": "Still present?"},
     "harder": {"type": "choice", "criteria": {"A": "A is harder", "B": "B is harder"}, "instructions": "Which is harder?"}
   }}
"#;

const GOOD: &str = r#"{"answers": {"real": {"score": 3}, "still_present": {"noul": 0.9}, "harder": {"probabilities": {"A": 0.7, "B": 0.3}}}}"#;

fn questions_of(prompt: &str) -> Map<String, Value> {
    parse_request(prompt).expect("prompt parses").1
}

/// Assert that nothing connected to `listener` (a connection would wait in its backlog).
fn assert_no_connection(listener: &TcpListener) {
    listener.set_nonblocking(true).expect("nonblocking");
    match listener.accept() {
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::WouldBlock, "unexpected accept error {e}"),
        Ok((_, peer)) => panic!("the adapter connected to {peer} for a refused request"),
    }
}

#[test]
fn success_returns_the_answers_and_posts_the_request_body() {
    let fake = serve(vec![(200, GOOD)]);
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(fake.port, 4, false), &request(PROMPT, &dir), &CancelToken::default()).unwrap();

    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(result.usage.requests, 1);
    let answers: Value = serde_json::from_str(&result.text).unwrap();
    assert_eq!(answers, serde_json::from_str::<Value>(GOOD).unwrap()["answers"]);

    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "POST /v1/systemone HTTP/1.1");
    let body: Value = serde_json::from_str(&seen[0].1).unwrap();
    assert_eq!(body["model"], "clef-flash");
    assert_eq!(body["state"], json!({"finding": "undo drops a command"}));
    assert_eq!(body["questions"], Value::Object(questions_of(PROMPT)));
    let log = std::fs::read_to_string(result.log_path).unwrap();
    assert!(log.contains("answers accepted"), "{log}");
    assert!(!log.contains("undo drops"), "the state must not be logged: {log}");
}

#[test]
fn key_mismatch_is_retried_then_infrastructure() {
    let short = r#"{"answers": {"real": {"score": 3}}}"#;
    let fake = serve(vec![(200, short), (200, short), (200, short), (200, short)]);
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(fake.port, 4, false), &request(PROMPT, &dir), &CancelToken::default()).unwrap();

    let Outcome::Transient { reason } = &result.outcome else { panic!("{:?}", result.outcome) };
    assert!(reason.contains("after 4 attempts"), "{reason}");
    assert!(reason.contains("do not match question keys"), "{reason}");
    assert!(result.text.is_empty());
    assert_eq!(result.usage.requests, 0);
    assert!(!result.outcome.counts_as_attempt());
    assert_eq!(fake.seen.lock().unwrap().len(), 4);
}

#[test]
fn http_500_is_retried_and_the_second_attempt_succeeds() {
    let fake = serve(vec![(500, "boom"), (200, GOOD)]);
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(fake.port, 4, false), &request(PROMPT, &dir), &CancelToken::default()).unwrap();

    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });
    assert_eq!(fake.seen.lock().unwrap().len(), 2);
    let log = std::fs::read_to_string(result.log_path).unwrap();
    assert!(log.contains("attempt 1/4 failed: HTTP 500: boom"), "{log}");
}

#[test]
fn out_of_range_noul_is_never_returned_as_an_answer() {
    let bad = r#"{"answers": {"real": {"score": 3}, "still_present": {"noul": 1.5}, "harder": {"probabilities": {"A": 0.7, "B": 0.3}}}}"#;
    let fake = serve(vec![(200, bad), (200, bad), (200, bad), (200, bad)]);
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(fake.port, 4, false), &request(PROMPT, &dir), &CancelToken::default()).unwrap();

    let Outcome::Transient { reason } = &result.outcome else { panic!("{:?}", result.outcome) };
    assert!(reason.contains("1.5 is outside [0, 1]"), "{reason}");
    assert!(result.text.is_empty());
}

#[test]
fn bad_prompts_are_refused_before_any_network_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let prompts = [
        "not json",
        "[1, 2]",
        r#"{"state": {}}"#,
        r#"{"state": {}, "questions": {}}"#,
        r#"{"state": [], "questions": {"n": {"type": "noul"}}}"#,
        r#"{"state": {}, "questions": {"n": {"type": "yesno"}}}"#,
        r#"{"state": {}, "questions": {"s": {"type": "score"}}}"#,
        r#"{"state": {}, "questions": {"c": {"type": "choice", "criteria": []}}}"#,
        r#"{"state": {}, "questions": {"n": {"type": "noul"}}, "extra": 1}"#,
    ];
    // check_model is on: the refusal must come before the /api/tags call too.
    let adapter = adapter(port, 4, true);
    for prompt in prompts {
        let dir = TempDir::new().unwrap();
        let result = run(&adapter, &request(prompt, &dir), &CancelToken::default()).unwrap();
        let Outcome::DriverError { reason } = &result.outcome else { panic!("{prompt}: {:?}", result.outcome) };
        assert!(reason.starts_with("bad Clef request"), "{reason}");
        assert!(!result.outcome.counts_as_attempt());
    }
    assert_no_connection(&listener);
}

#[test]
fn write_sessions_and_sandbox_prefixes_are_refused_before_any_network_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = TempDir::new().unwrap();

    let mut write = request(PROMPT, &dir);
    write.write = true;
    let result = run(&adapter(port, 4, true), &write, &CancelToken::default()).unwrap();
    assert!(matches!(result.outcome, Outcome::DriverError { .. }), "{:?}", result.outcome);

    let mut wrapped = request(PROMPT, &dir);
    wrapped.sandbox_prefix = vec!["bwrap".into(), "--ro-bind".into(), "/".into(), "/".into(), "--".into()];
    let result = run(&adapter(port, 4, true), &wrapped, &CancelToken::default()).unwrap();
    let Outcome::DriverError { reason } = &result.outcome else { panic!("{:?}", result.outcome) };
    assert!(reason.contains("sandbox prefix"), "{reason}");
    assert_no_connection(&listener);
}

#[test]
fn a_missing_model_is_infrastructure_and_no_post_is_made() {
    let fake = serve(vec![(200, r#"{"models": [{"name": "other-model:latest"}]}"#)]);
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(fake.port, 4, true), &request(PROMPT, &dir), &CancelToken::default()).unwrap();

    let Outcome::Transient { reason } = &result.outcome else { panic!("{:?}", result.outcome) };
    assert!(reason.starts_with("Clef model unavailable"), "{reason}");
    assert!(reason.contains("'clef-flash' is not listed"), "{reason}");
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "GET /api/tags HTTP/1.1");
}

#[test]
fn a_server_that_is_down_is_infrastructure() {
    let port = {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(port, 4, true), &request(PROMPT, &dir), &CancelToken::default()).unwrap();
    let Outcome::Transient { reason } = &result.outcome else { panic!("{:?}", result.outcome) };
    assert!(reason.starts_with("Clef model unavailable"), "{reason}");
}

#[test]
fn a_listed_model_with_a_tag_passes_the_check_and_then_posts() {
    let fake = serve(vec![(200, r#"{"models": [{"name": "clef-flash:latest"}]}"#), (200, GOOD)]);
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(fake.port, 4, true), &request(PROMPT, &dir), &CancelToken::default()).unwrap();

    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen[0].0, "GET /api/tags HTTP/1.1");
    assert_eq!(seen[1].0, "POST /v1/systemone HTTP/1.1");
}

#[test]
fn check_model_false_skips_the_tags_call() {
    let fake = serve(vec![(200, GOOD)]);
    let dir = TempDir::new().unwrap();
    let result = run(&adapter(fake.port, 4, false), &request(PROMPT, &dir), &CancelToken::default()).unwrap();

    assert_eq!(result.outcome, Outcome::Completed { rc: 0 });
    let seen = fake.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "POST /v1/systemone HTTP/1.1");
}

#[test]
fn a_cancelled_session_makes_no_call() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let dir = TempDir::new().unwrap();
    let cancel = CancelToken::default();
    cancel.cancel();
    let result = run(&adapter(port, 4, true), &request(PROMPT, &dir), &cancel).unwrap();
    assert_eq!(result.outcome, Outcome::Killed { reason: StopReason::Cancelled });
    assert_no_connection(&listener);
}

#[test]
fn a_non_loopback_host_is_refused_unless_allow_remote() {
    let url = "http://10.20.30.40:11434/v1/systemone";
    let refused = Provider { name: "ollama-local".into(), adapter: "clef".into(), url: Some(url.into()), ..Provider::default() };
    let err = ClefAdapter::for_provider(&refused).unwrap_err();
    assert!(err.contains("not loopback") && err.contains("allow_remote"), "{err}");

    // Settings only: nothing connects here.
    let allowed = Provider { allow_remote: Some(true), ..refused };
    let adapter = ClefAdapter::for_provider(&allowed).unwrap();
    assert_eq!(adapter.settings.endpoint.host, "10.20.30.40");
    assert!(adapter.settings.allow_remote);
}

#[test]
fn provider_defaults_are_the_py_defaults() {
    let adapter = ClefAdapter::for_provider(&Provider { adapter: "clef".into(), ..Provider::default() }).unwrap();
    let s = &adapter.settings;
    assert_eq!((s.endpoint.host.as_str(), s.endpoint.port, s.endpoint.path.as_str()), ("127.0.0.1", 11434, "/v1/systemone"));
    assert_eq!(s.retries, CLEF_RETRIES_DEFAULT);
    assert_eq!(s.retries, 4);
    assert_eq!(s.timeout, Duration::from_secs(CLEF_TIMEOUT_S_DEFAULT));
    assert_eq!(s.retry_backoff, Duration::from_secs(3));
    assert!(s.check_model);
    assert!(!s.allow_remote);
}

#[test]
fn check_answers_checks_each_type_and_the_keys() {
    let questions = questions_of(PROMPT);
    // The inner `answers` object of a response body.
    let answers = |text: &str| -> Map<String, Value> {
        serde_json::from_str::<Value>(text).unwrap()["answers"].as_object().unwrap().clone()
    };
    assert!(check_answers(&questions, &answers(GOOD)).is_ok());

    // score is an index into the 5 criteria
    let high = GOOD.replace("\"score\": 3", "\"score\": 5");
    assert!(check_answers(&questions, &answers(&high)).unwrap_err().contains("score 5 is outside 0..=4"));
    // choice probabilities must be in [0, 1] and keyed by the criteria
    let big = GOOD.replace("\"A\": 0.7", "\"A\": 1.7");
    assert!(check_answers(&questions, &answers(&big)).unwrap_err().contains("outside [0, 1]"));
    let wrong = GOOD.replace("\"B\": 0.3", "\"C\": 0.3");
    assert!(check_answers(&questions, &answers(&wrong)).unwrap_err().contains("do not match criteria"));
    // a missing number
    let missing = GOOD.replace("{\"noul\": 0.9}", "{\"yes\": 0.9}");
    assert!(check_answers(&questions, &answers(&missing)).unwrap_err().contains("no number at 'noul'"));
}

#[test]
fn parse_request_accepts_surrounding_whitespace_and_rejects_extra_keys() {
    let (state, questions) = parse_request(&format!("\n  {}  \n", PROMPT.trim())).unwrap();
    assert!(state.is_object());
    assert_eq!(questions.len(), 3);
    let err = parse_request(r#"{"state": {}, "questions": {"n": {"type": "noul"}}, "model": "x"}"#).unwrap_err();
    assert!(err.contains("unexpected top-level key 'model'"), "{err}");
}
