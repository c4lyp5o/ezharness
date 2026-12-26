//! Running a connector process: start it (sandboxed when bubblewrap is
//! available), talk to it over stdin/stdout, restart it with backoff.
use super::proto::{In, Out};
use super::Input;
use crate::rt::Runtime;
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, Stdio};
use std::sync::mpsc::{self, Sender};
use std::time::{Duration, Instant};

pub struct Connector {
    pub exe: PathBuf,
    /// What of the filesystem it needs to see: the program, or its plugin's folder.
    show: PathBuf,
    /// The connector's own folder (login, crypto store, downloads). The only
    /// place it may write.
    pub state: PathBuf,
    /// Extra environment for the connector (its own settings, `RUST_LOG`).
    env: Vec<(String, String)>,
    child: Option<Child>,
    writer: Option<Sender<String>>,
    /// Bumped on every start, so lines from a previous process are ignored.
    pub generation: u64,
    pub ready: bool,
    /// Messages to deliver once the (re)started connector says it's ready.
    backlog: Vec<String>,
    next_req: u64,
    failures: u32,
    started: Instant,
    restart_at: Option<Instant>,
}

impl Connector {
    pub fn new(exe: PathBuf, show: PathBuf, state: PathBuf, env: Vec<(String, String)>) -> Self {
        Connector { exe, show, state, env, child: None, writer: None, generation: 0, ready: false, backlog: vec![], next_req: 0, failures: 0, started: Instant::now(), restart_at: None }
    }

    pub fn start(&mut self, rt: &Runtime, hello: &Out, events: &Sender<Input>) -> Result<(), String> {
        std::fs::create_dir_all(&self.state).map_err(|e| format!("{}: {e}", self.state.display()))?;
        let args = vec!["serve".to_string(), "--state".to_string(), self.state.display().to_string()];
        let mut cmd = rt.sandbox.helper_command(&self.exe, &args, &self.show, &self.state);
        cmd.envs(self.env.iter().map(|(k, v)| (k, v)));
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit());
        let mut child = cmd.spawn().map_err(|e| format!("could not start {}: {e}", self.exe.display()))?;
        self.generation += 1;
        let generation = self.generation;
        let stdout = child.stdout.take().ok_or("connector has no stdout")?;
        let mut stdin = child.stdin.take().ok_or("connector has no stdin")?;
        let ev = events.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if line.trim().is_empty() {
                    continue;
                }
                let msg = serde_json::from_str::<In>(&line).unwrap_or_else(|e| In::Log { level: "warn".into(), message: format!("unreadable line from the connector ({e}): {}", super::render::clip(&line, 200)) });
                if ev.send(Input::Conn(generation, msg)).is_err() {
                    return;
                }
            }
            let _ = ev.send(Input::ConnExit(generation));
        });
        let (wtx, wrx) = mpsc::channel::<String>();
        std::thread::spawn(move || {
            for line in wrx {
                if stdin.write_all(line.as_bytes()).and_then(|_| stdin.write_all(b"\n")).and_then(|_| stdin.flush()).is_err() {
                    break;
                }
            }
        });
        self.child = Some(child);
        self.writer = Some(wtx);
        self.ready = false;
        self.started = Instant::now();
        self.write(hello);
        Ok(())
    }

    fn write(&self, op: &Out) {
        if let (Some(w), Ok(line)) = (&self.writer, serde_json::to_string(op)) {
            let _ = w.send(line);
        }
    }

    /// Send now, or once the connector is (back) up. Typing indicators are
    /// not worth queueing.
    pub fn send(&mut self, op: Out) {
        if self.ready {
            self.write(&op);
        } else if !matches!(op, Out::Typing { .. } | Out::PrivateSend { .. }) && self.backlog.len() < 500
            && let Ok(line) = serde_json::to_string(&op)
        {
            self.backlog.push(line);
        }
    }

    pub fn on_ready(&mut self) {
        self.ready = true;
        if let Some(w) = &self.writer {
            for line in self.backlog.drain(..) {
                let _ = w.send(line);
            }
        }
    }

    pub fn next_req(&mut self) -> u64 {
        self.next_req += 1;
        self.next_req
    }

    /// The process ended, or can't be heard anymore: schedule a restart with backoff. Returns the delay.
    pub fn on_exit(&mut self) -> Duration {
        self.ready = false;
        self.writer = None;
        // It may only have closed its output, and then waiting could last forever.
        self.end_child(Duration::from_secs(2));
        if self.started.elapsed() > Duration::from_secs(120) {
            self.failures = 0;
        }
        let delay = Duration::from_secs([1, 2, 5, 10, 30, 60][self.failures.min(5) as usize]);
        self.failures += 1;
        self.restart_at = Some(Instant::now() + delay);
        delay
    }

    pub fn restart_due(&mut self) -> bool {
        if self.restart_at.is_some_and(|t| Instant::now() >= t) {
            self.restart_at = None;
            return true;
        }
        false
    }

    pub fn shutdown(&mut self) {
        self.write(&Out::Shutdown);
        self.writer = None;
        self.end_child(Duration::from_secs(3));
    }

    /// Give it this long to end by itself.
    fn end_child(&mut self, grace: Duration) {
        if let Some(mut c) = self.child.take() {
            let deadline = Instant::now() + grace;
            while Instant::now() < deadline {
                if let Ok(Some(_)) = c.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
