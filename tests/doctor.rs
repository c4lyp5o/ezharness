use serde_json::Value;
use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

struct Fixture(PathBuf);

impl Fixture {
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ezharness"));
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("EZHARNESS_HOME", self.0.join("profile"))
            .args(["-C"])
            .arg(self.0.join("workspace"));
        // Windows can't open a network connection without it.
        if let Some(root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", root);
        }
        command
    }

    fn doctor(&self) -> Output {
        self.command()
            .args(["--sandbox", "off", "doctor", "--json"])
            .output()
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn json(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap()
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["name"] == name)
        .unwrap()
}

#[test]
fn doctor_reports_local_setup_without_creating_state_or_exposing_configuration() {
    let dir = std::env::temp_dir().join(format!("ezh-doctor-{}", std::process::id()));
    fs::create_dir_all(dir.join("workspace")).unwrap();
    let fixture = Fixture(dir);
    let profile = fixture.0.join("profile");
    let workspace_state = fixture.0.join("workspace/.ezharness");

    let output = fixture.doctor();
    assert_eq!(output.status.code(), Some(2));
    let report = json(&output);
    assert_eq!(report["schema_version"], 1);
    assert_eq!(check(&report, "model")["status"], "error");
    assert!(!profile.exists());
    assert!(!workspace_state.exists());

    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join(".env"), "EZHARNESS_MODEL=private-model\nEZHARNESS_API_KEY=private-key\nEZHARNESS_BASE_URL=https://private-host.invalid/v1\n").unwrap();
    fs::write(
        profile.join("memory-matrix-owner.json"),
        r#"["@private-bot:test","@private-user:test"]"#,
    )
    .unwrap();
    fs::create_dir_all(profile.join("connectors/matrix")).unwrap();
    fs::write(
        profile.join("connectors/matrix/session.json"),
        "private-login-token",
    )
    .unwrap();
    // This lock is present even though there is no running fixture connector.
    // Setup inspection must not open the crypto store.
    fs::write(profile.join("connectors/matrix/store.lock"), "fixture").unwrap();
    let output = fixture.doctor();
    let report = json(&output);
    assert!(output.status.success());
    assert_eq!(check(&report, "memory_matrix_link")["status"], "ok");
    assert_eq!(check(&report, "matrix_login")["status"], "ok");
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("private-")
    );
    for unused in ["cache", "memory.sqlite3", "plugin-store", "SOUL.md"] {
        assert!(!profile.join(unused).exists());
    }
    assert!(!workspace_state.exists());

    // The backup says when it last worked.
    assert_eq!(check(&report, "backup")["status"], "optional");
    fs::create_dir_all(profile.join("backup")).unwrap();
    fs::write(profile.join("backup/settings.json"), "{}").unwrap();
    let now = std::time::UNIX_EPOCH.elapsed().unwrap().as_secs();
    for (last, status) in [("".to_string(), "warning"), (format!("{{\"time\": {}}}", now - 60), "ok"), (format!("{{\"time\": {}}}", now - 3 * 86_400), "warning")] {
        fs::write(profile.join("backup/last.json"), &last).unwrap();
        assert_eq!(check(&json(&fixture.doctor()), "backup")["status"], status, "{last}");
    }

    // A sandbox that's weaker than it should be is only fine if it was chosen.
    // Nothing is on this PATH, so bubblewrap isn't there.
    for (chosen, fine) in [("landlock", true), ("auto", false)] {
        let output = fixture.command().env("PATH", "").args(["--sandbox", chosen, "doctor", "--json"]).output().unwrap();
        let report = json(&output);
        let sandbox = check(&report, "sandbox");
        let detail = sandbox["detail"].as_str().unwrap();
        // Where the kernel has no Landlock, it's another message.
        if detail.contains("Landlock") {
            assert_eq!(sandbox["status"], if fine { "ok" } else { "warning" }, "{detail}");
        }
    }

    fs::write(
        profile.join("config.toml"),
        "[extra]\nsecret ='private-invalid-config'",
    )
    .unwrap();
    let output = fixture.doctor();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(check(&json(&output), "config")["status"], "error");
    assert!(
        !String::from_utf8(output.stdout)
            .unwrap()
            .contains("private-")
    );
}

#[test]
fn doctor_model_probe_is_opt_in_and_redacts_provider_output() {
    let dir = std::env::temp_dir().join(format!("ezh-doctor-probe-{}", std::process::id()));
    fs::create_dir_all(dir.join("workspace")).unwrap();
    let fixture = Fixture(dir);
    let server = tiny_http::Server::http(("127.0.0.1", 0)).unwrap();
    let url = format!("http://{}/v1", server.server_addr());
    let command = |provider: &str| {
        let mut cmd = fixture.command();
        cmd.env("EZHARNESS_PROVIDER", provider)
            .env("EZHARNESS_BASE_URL", &url)
            .env("EZHARNESS_MODEL", "configured-fixture-model")
            .args(["--sandbox", "off", "-m", "override-fixture-model", "doctor", "--json"]);
        cmd
    };

    let output = command("openai").output().unwrap();
    assert!(output.status.success());
    assert!(server.try_recv().unwrap().is_none());
    assert!(!json(&output)["checks"].to_string().contains("model_connection"));

    std::thread::scope(|scope| {
        let endpoint = scope.spawn(|| {
            for (path, payload, status) in [
                ("/v1/chat/completions", r#"{"choices":[{"message":{"content":"OK fixture-response"}}]}"#, 200),
                ("/v1/messages", r#"{"content":[{"type":"text","text":"OK fixture-response"}]}"#, 200),
                ("/v1/messages", r#"{"error":{"message":"fixture-response is private"}}"#, 401),
            ] {
                // After each probe, the ezllm handshake: this endpoint isn't ezllm.
                let mut request = loop {
                    let request = server.recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap().expect("explicit provider probe");
                    if request.url() != "/v1/ezllm" {
                        break request;
                    }
                    request.respond(tiny_http::Response::from_string("{}").with_status_code(404)).unwrap();
                };
                assert_eq!(request.url(), path);
                let mut raw = String::new();
                request.as_reader().take(8192).read_to_string(&mut raw).unwrap();
                let body: Value = serde_json::from_str(&raw).unwrap();
                assert_eq!(body["model"], "override-fixture-model");
                assert_eq!(body["stream"], false);
                assert!(body.get("tools").is_none());
                assert!(raw.contains("Reply with OK."));
                request.respond(tiny_http::Response::from_string(payload).with_status_code(status)).unwrap();
            }
            let last = server.recv_timeout(std::time::Duration::from_secs(5)).unwrap().expect("ezllm handshake");
            assert_eq!(last.url(), "/v1/ezllm");
            last.respond(tiny_http::Response::from_string("{}").with_status_code(404)).unwrap();
        });
        for (provider, code) in [("openai", 0), ("anthropic", 0), ("anthropic", 2)] {
            let output = command(provider).arg("--check-model").output().unwrap();
            assert_eq!(output.status.code(), Some(code));
            let result = json(&output);
            assert_eq!(check(&result, "model_connection")["status"], if code == 0 { "ok" } else { "error" });
            assert_eq!(check(&result, "ezllm")["status"], "ok");
            assert!(!result.to_string().contains("fixture-response"));
            assert!(!result.to_string().contains("override-fixture-model"));
            assert!(!result.to_string().contains(&url));
        }
        endpoint.join().unwrap();
    });
    assert!(!fixture.0.join("profile").exists());
    assert!(!fixture.0.join("workspace/.ezharness").exists());
}

#[test]
fn print_says_when_it_waits_for_piped_input() {
    let fixture = Fixture(std::env::temp_dir().join(format!("ezharness-piped-{}", std::process::id())));
    fs::create_dir_all(fixture.0.join("workspace")).unwrap();
    let mut run = fixture.command().env("EZHARNESS_MODEL", "m").args(["-p", "hi"])
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    let (tell, told) = std::sync::mpsc::channel();
    let said = BufReader::new(run.stderr.take().unwrap());
    std::thread::spawn(move || {
        for line in said.lines().map_while(Result::ok) {
            let _ = tell.send(line);
        }
    });
    let heard = told.recv_timeout(std::time::Duration::from_secs(20));
    let _ = run.kill();
    let _ = run.wait();
    assert!(heard.as_ref().is_ok_and(|l| l.contains("< /dev/null")), "{heard:?}");
}

#[test]
fn a_memory_backup_leaves_no_project_folder() {
    let dir = std::env::temp_dir().join(format!("ezh-memory-backup-{}", std::process::id()));
    fs::create_dir_all(dir.join("workspace")).unwrap();
    fs::create_dir_all(dir.join("profile")).unwrap();
    let fixture = Fixture(dir);
    let to = fixture.0.join("copy.sqlite3");

    let output = fixture.command().args(["memory", "backup"]).arg(&to).output().unwrap();

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(to.is_file());
    // The nightly backup runs in a new folder each time, so one would be left every night.
    assert!(!fixture.0.join("profile/projects").exists());
}

/// Their files end in `.exe` on Windows.
#[test]
fn doctor_finds_the_connector_and_other_programs_on_path() {
    let dir = std::env::temp_dir().join(format!("ezh-doctor-path-{}", std::process::id()));
    fs::create_dir_all(dir.join("workspace")).unwrap();
    fs::create_dir_all(dir.join("bin")).unwrap();
    let fixture = Fixture(dir);
    let bin = fixture.0.join("bin");
    for program in ["ezharness-matrix", "ffmpeg"] {
        fs::copy(env!("CARGO_BIN_EXE_ezharness"), bin.join(format!("{program}{}", std::env::consts::EXE_SUFFIX))).unwrap();
    }

    let output = fixture.command().env("PATH", &bin).args(["--sandbox", "off", "doctor", "--json"]).output().unwrap();

    let report = json(&output);
    assert_eq!(check(&report, "connector")["status"], "ok");
    assert_eq!(check(&report, "ffmpeg")["status"], "ok");
    assert_eq!(check(&report, "tesseract")["status"], "optional");
}

#[cfg(unix)]
#[test]
fn a_home_behind_a_link_works_from_the_first_start() {
    let dir = std::env::temp_dir().join(format!("ezh-linked-home-{}", std::process::id()));
    fs::create_dir_all(dir.join("workspace")).unwrap();
    fs::create_dir_all(dir.join("real")).unwrap();
    let fixture = Fixture(dir);
    // As where `/home` is a link to `/var/home`.
    std::os::unix::fs::symlink(fixture.0.join("real"), fixture.0.join("home")).unwrap();

    let output = fixture.command().env_remove("EZHARNESS_HOME").env("HOME", fixture.0.join("home")).args(["memory", "project", "probe"]).output().unwrap();

    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert!(fixture.0.join("real/.ezharness/memory.sqlite3").is_file());
}
