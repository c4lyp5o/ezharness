//! Fixed host operations. No shell, caller-selected socket or generic API.
use super::*;
use reqwest::blocking::Client;
use std::io::Read;
use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    zvariant::OwnedObjectPath,
};

type ResultOf<T> = Result<T, String>;
const TIME: Duration = Duration::from_secs(5);
const MANAGER: &str = "org.freedesktop.systemd1";
const UNIT: &str = "org.freedesktop.systemd1.Unit";
const SERVICE: &str = "org.freedesktop.systemd1.Service";

fn eligible(name: &str, docker: bool) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with(['-', '.'])
        && (docker || name.ends_with(".service"))
        && !name.to_ascii_lowercase().contains("ezharness")
        && name.bytes().all(|b| {
            b.is_ascii_alphanumeric() || b"._-".contains(&b) || (!docker && b"@:".contains(&b))
        })
}

fn client(socket: bool) -> ResultOf<Client> {
    let mut b = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(TIME);
    if socket {
        b = b.unix_socket("/var/run/docker.sock");
    }
    b.build().map_err(|_| "HTTP client unavailable".into())
}

fn health(text: &str, url: &str) -> ResultOf<Value> {
    let exact = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('>'))
        .flat_map(str::split_whitespace)
        .any(|word| word.trim_matches(['`', '"', '\'', '<', '>']) == url);
    if !exact
        || !regex::Regex::new(
            r"^http://(127\.0\.0\.1|localhost|\[::1\])(:[0-9]{1,5})?(/[a-zA-Z0-9_./~-]*)?$",
        )
        .unwrap()
        .is_match(url)
        || url.contains("/.")
    {
        return Err("Type an exact HTTP loopback URL in this request, without credentials, query or fragment.".into());
    }
    let start = Instant::now();
    let response = client(false)?
        .get(url.replacen("http://localhost", "http://127.0.0.1", 1))
        .send()
        .map_err(|_| "Local endpoint unavailable or timed out")?;
    Ok(json!({"status":response.status().as_u16(),"milliseconds":start.elapsed().as_millis()}))
}

fn resources() -> ResultOf<Value> {
    let read = |p| std::fs::read_to_string(p).map_err(|_| "Host metrics unavailable");
    let mem = read("/proc/meminfo")?
        .lines()
        .filter(|s| {
            matches!(
                s.split(':').next(),
                Some("MemTotal" | "MemAvailable" | "SwapTotal" | "SwapFree")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut disks = vec![];
    for line in read("/proc/self/mounts")?.lines() {
        let mut fields = line.split_whitespace();
        let (Some(dev), Some(path), Some(fs)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        if path != "/"
            && (!dev.starts_with("/dev/")
                || !matches!(fs, "ext4" | "xfs" | "btrfs" | "ext3" | "vfat"))
        {
            continue;
        }
        let Ok(p) = std::ffi::CString::new(path) else {
            continue;
        };
        // statvfs initializes the output on success.
        let mut st = std::mem::MaybeUninit::uninit();
        if unsafe { libc::statvfs(p.as_ptr(), st.as_mut_ptr()) } == 0 {
            let st = unsafe { st.assume_init() };
            disks.push(json!({"mount":path,"bytes":st.f_blocks*st.f_frsize,"available":st.f_bavail*st.f_frsize}));
        }
        if disks.len() >= 64 {
            break;
        }
    }
    let stat = read("/proc/stat")?;
    Ok(
        json!({"boot_unix":stat.lines().find_map(|s|s.strip_prefix("btime ")),"uptime_seconds":read("/proc/uptime")?.split_whitespace().next(),"load":read("/proc/loadavg")?.split_whitespace().take(3).collect::<Vec<_>>(),"memory":mem,"filesystems":disks}),
    )
}

mod filter;

fn logs(lines: impl Iterator<Item = String>) -> Value {
    let mut size = 0;
    let mut counts = std::collections::BTreeMap::new();
    for line in filter::excerpts(lines).into_iter().take(50) {
        size += line.len();
        if size > 8192 {
            break;
        }
        *counts.entry(line).or_insert(0) += 1;
    }
    json!({"untrusted_error_excerpts":counts,"minutes":30})
}

fn since() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(1800)
}

fn docker(path: &str, write: bool) -> ResultOf<Vec<u8>> {
    let c = client(true)?;
    let url = format!("http://localhost{path}");
    let req = if write { c.post(url) } else { c.get(url) };
    let mut data = vec![];
    req.send()
        .and_then(|r| r.error_for_status())
        .map_err(
            |_| "Docker unavailable, access denied or action failed. Check state before retrying.",
        )?
        .take(4_194_305)
        .read_to_end(&mut data)
        .map_err(|_| "Docker response incomplete")?;
    if data.len() > 4_194_304 {
        return Err("Docker response too large".into());
    }
    Ok(data)
}
fn get(path: &str) -> ResultOf<Value> {
    serde_json::from_slice(&docker(path, false)?).map_err(|_| "Invalid Docker response".into())
}
fn containers() -> ResultOf<Vec<Value>> {
    let data = get("/containers/json?all=1")?;
    container_rows(&data)
}

fn container_rows(data: &Value) -> ResultOf<Vec<Value>> {
    Ok(data
        .as_array()
        .ok_or("No inventory")?
        .iter()
        .filter_map(|v| {
            let name = v["Names"][0].as_str()?.strip_prefix('/')?;
            let id = v["Id"].as_str()?;
            (eligible(name, true) && id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()))
                .then(|| json!({"name":name,"id":id,"state":v["State"],"status":v["Status"]}))
        })
        .collect())
}
fn container(name: &str) -> ResultOf<String> {
    containers()?
        .iter()
        .find(|c| c["name"] == name)
        .and_then(|v| v["id"].as_str())
        .map(str::to_owned)
        .ok_or("Container unavailable".into())
}

fn bus(user: bool) -> ResultOf<Connection> {
    let addr = if user {
        format!("unix:path=/run/user/{}/bus", unsafe { libc::geteuid() })
    } else {
        "unix:path=/run/dbus/system_bus_socket".into()
    };
    Builder::address(addr.as_str())
        .and_then(|b| b.method_timeout(TIME).build())
        .map_err(|_| "System bus unavailable".into())
}
fn manager(bus: &Connection) -> ResultOf<Proxy<'_>> {
    Proxy::new(
        bus,
        MANAGER,
        "/org/freedesktop/systemd1",
        "org.freedesktop.systemd1.Manager",
    )
    .map_err(|_| "Manager unavailable".into())
}
type UnitRow = (
    String,
    String,
    String,
    String,
    String,
    String,
    OwnedObjectPath,
    u32,
    String,
    OwnedObjectPath,
);
fn units(bus: &Connection) -> ResultOf<Vec<Value>> {
    let rows: Vec<UnitRow> = manager(bus)?
        .call("ListUnits", &())
        .map_err(|_| "Cannot list services")?;
    Ok(unit_rows(rows))
}

fn unit_rows(rows: Vec<UnitRow>) -> Vec<Value> {
    rows.into_iter()
        .filter(|r| eligible(&r.0, false))
        .map(|r| json!({"name":r.0,"state":r.3,"substate":r.4}))
        .collect()
}
fn unit(bus: &Connection, name: &str) -> ResultOf<OwnedObjectPath> {
    let path: OwnedObjectPath = manager(bus)?
        .call("GetUnit", &(name,))
        .map_err(|_| "Use an existing loaded service from list")?;
    let u = Proxy::new(bus, MANAGER, path.as_str(), UNIT).map_err(|_| "Service unavailable")?;
    if u.get_property::<String>("Id").as_deref() != Ok(name)
        || u.get_property::<String>("LoadState").as_deref() != Ok("loaded")
    {
        return Err("Use a loaded service's canonical name".into());
    }
    drop(u);
    Ok(path)
}

fn authorize(ctx: &ToolCtx, body: String) -> ResultOf<()> {
    let uncertain = lock(&ctx.ctl.cut_off)
        .iter()
        .any(|c| c["name"] == "host_admin");
    if !uncertain && ctx.ctl.admin() {
        return Ok(());
    }
    let why = if uncertain {
        "Previous outcome uncertain. Verify state before approving another action."
    } else {
        "This may interrupt service."
    };
    ask(
        ctx,
        Deed::other(ADMIN, &body, Rule::Never(why.into())),
        gate::Prompt::Admin,
        body,
        why.into(),
        vec![],
        Some((
            "host_admin".into(),
            "Allow all supported service and container starts, stops and restarts this session"
                .into(),
        )),
        None,
    )?;
    lock(&ctx.ctl.cut_off).retain(|c| c["name"] != "host_admin");
    Ok(())
}
fn operation(ctx: &ToolCtx, name: &str, args: &Value) -> ResultOf<Value> {
    let epoch = || {
        ctx.ctl
            .admin_epoch
            .load(std::sync::atomic::Ordering::SeqCst)
    };
    let before = epoch();
    let admin = name == "host_admin";
    let allowed = || {
        host_enabled(ctx.ctl, ctx.interactive, ctx.depth)
            && ctx.cfg.run_commands
            && !ctx.cfg.scheduled_research
            && !ctx.ctl.cancelled()
            && (!admin || ctx.ctl.mode() != Mode::Plan)
            && epoch() == before
    };
    if !allowed() {
        return Err("Host access unavailable".into());
    }
    let check = if admin { "change" } else { req(args, "check")? };
    match check {
        "resources" => return resources(),
        "health" => return health(&lock(&ctx.ctl.health_text), req(args, "url")?),
        "list" | "details" | "logs" => {}
        "change" if admin => {}
        _ => return Err("Unknown host check".into()),
    }
    let scope = req(args, "scope")?;
    let user = scope == "user";
    let is_docker = scope == "docker";
    if !matches!(scope, "system" | "user" | "docker") {
        return Err("Unknown scope".into());
    }
    if check == "list" {
        return if is_docker {
            Ok(json!(containers()?))
        } else {
            Ok(json!(units(&bus(user)?)?))
        };
    }
    let target = req(args, "target")?;
    if !eligible(target, is_docker) {
        return Err("Invalid or protected target".into());
    }
    let action = if admin { req(args, "action")? } else { "" };
    let method = match action {
        "start" => "Start",
        "stop" => "Stop",
        "restart" => "Restart",
        "" if !admin => "",
        _ => return Err("Unsupported action".into()),
    };
    let prompt = format!("{method} {scope} {target}?");
    if is_docker {
        let id = container(target)?;
        let root = format!("/containers/{id}");
        if admin {
            authorize(ctx, prompt)?;
            if container(target)? != id || !allowed() {
                return Err("Target or approval changed".into());
            }
            docker(&format!("{root}/{action}"), true).map_err(|e| {
                ctx.ctl.revoke_admin();
                format!("{e} Manual command: docker {action} {target}")
            })?;
            return Ok(json!({"requested":action,"verify":target}));
        }
        if check == "logs" {
            let bytes = docker(
                &format!("{root}/logs?stderr=1&stdout=1&tail=500&since={}", since()),
                false,
            )?;
            let mut data = &bytes[..];
            let mut plain = Vec::new();
            while data.len() >= 8 && matches!(data[0], 1 | 2) && data[1..4] == [0, 0, 0] {
                let n = u32::from_be_bytes(data[4..8].try_into().unwrap()) as usize;
                if n > data.len() - 8 {
                    return Err("Incomplete log frame".into());
                }
                plain.extend_from_slice(data.get(8..8 + n).ok_or("Incomplete log frame")?);
                data = &data[8 + n..];
            }
            plain.extend_from_slice(data);
            return Ok(logs(
                String::from_utf8_lossy(&plain)
                    .lines()
                    .rev()
                    .map(str::to_owned),
            ));
        }
        let v = get(&format!("{root}/json?size=true"))?;
        let stats = get(&format!("{root}/stats?stream=false&one-shot=true")).unwrap_or_default();
        return Ok(
            json!({"state":v["State"]["Status"],"health":v["State"]["Health"]["Status"],"restarts":v["RestartCount"],"writable_bytes":v["SizeRw"],"memory":stats["memory_stats"]["usage"],"cpu_ns":stats["cpu_stats"]["cpu_usage"]["total_usage"]}),
        );
    }
    let b = bus(user)?;
    let path = unit(&b, target)?;
    if check == "logs" {
        return journal_logs(target, user);
    }
    let u = Proxy::new(&b, MANAGER, path.as_str(), UNIT).map_err(|_| "Service unavailable")?;
    if admin {
        authorize(ctx, prompt)?;
        if unit(&b, target)? != path || !allowed() {
            return Err("Target or approval changed".into());
        }
        let flag = if user { "--user " } else { "" };
        let _: OwnedObjectPath = u.call(method, &("fail",)).map_err(|_| {
            ctx.ctl.revoke_admin();
            format!("Action unavailable or outcome uncertain. Verify state first. Manual command: systemctl {flag}{action} {target}")
        })?;
        return Ok(json!({"queued":action,"verify":target}));
    }
    let svc = Proxy::new(&b, MANAGER, path.as_str(), SERVICE).map_err(|_| "Service unavailable")?;
    Ok(
        json!({"state":u.get_property::<String>("ActiveState").ok(),"result":svc.get_property::<String>("Result").ok(),"restarts":svc.get_property::<u32>("NRestarts").ok()}),
    )
}
pub(super) fn run(ctx: &ToolCtx, name: &str, args: &Value) -> ResultOf<ToolResult> {
    Ok(ToolResult::ok(
        operation(ctx, name, args)?.to_string(),
        name,
    ))
}

// Resolve the journal API at runtime so installations without systemd still start.
fn journal_logs(target: &str, user: bool) -> ResultOf<Value> {
    use std::ffi::{CString, c_char, c_void};
    type Journal = *mut c_void;
    let unavailable = "Journal unavailable";
    // Symbols follow sd-journal.h. All native pointers stay within this call,
    // and field bytes are copied before moving the cursor or closing the journal.
    unsafe {
        let lib = libloading::Library::new("libsystemd.so.0").map_err(|_| unavailable)?;
        let open = lib
            .get::<unsafe extern "C" fn(*mut Journal, i32) -> i32>(b"sd_journal_open")
            .map_err(|_| unavailable)?;
        let close = lib
            .get::<unsafe extern "C" fn(Journal)>(b"sd_journal_close")
            .map_err(|_| unavailable)?;
        let add = lib
            .get::<unsafe extern "C" fn(Journal, *const c_void, usize) -> i32>(
                b"sd_journal_add_match",
            )
            .map_err(|_| unavailable)?;
        let tail = lib
            .get::<unsafe extern "C" fn(Journal) -> i32>(b"sd_journal_seek_tail")
            .map_err(|_| unavailable)?;
        let prev = lib
            .get::<unsafe extern "C" fn(Journal) -> i32>(b"sd_journal_previous")
            .map_err(|_| unavailable)?;
        let time = lib
            .get::<unsafe extern "C" fn(Journal, *mut u64) -> i32>(b"sd_journal_get_realtime_usec")
            .map_err(|_| unavailable)?;
        let field=lib.get::<unsafe extern "C" fn(Journal,*const c_char,*mut *const c_void,*mut usize)->i32>(b"sd_journal_get_data").map_err(|_|unavailable)?;
        let mut j = std::ptr::null_mut();
        if open(&mut j, 1) < 0 {
            return Err(unavailable.into());
        }
        let result = (|| {
            let key = if user {
                "_SYSTEMD_USER_UNIT"
            } else {
                "_SYSTEMD_UNIT"
            };
            let mut filters = vec![format!("{key}={target}")];
            if user {
                filters.push(format!("_UID={}", libc::geteuid()))
            }
            for filter in filters {
                let value = CString::new(filter).map_err(|_| unavailable)?;
                if add(j, value.as_ptr().cast(), 0) < 0 {
                    return Err(unavailable.into());
                }
            }
            if tail(j) < 0 {
                return Err(unavailable.into());
            }
            let mut lines = vec![];
            for _ in 0..500 {
                let mut stamp = 0;
                if prev(j) <= 0 || time(j, &mut stamp) < 0 || stamp / 1_000_000 < since() {
                    break;
                }
                let mut data = std::ptr::null();
                let mut len = 0;
                if field(j, c"MESSAGE".as_ptr(), &mut data, &mut len) >= 0
                    && (8..=1032).contains(&len)
                {
                    let bytes = std::slice::from_raw_parts(data.cast::<u8>(), len);
                    lines.push(String::from_utf8_lossy(&bytes[8..]).into_owned());
                }
            }
            Ok(logs(lines.into_iter()))
        })();
        close(j);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_health_only() {
        let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
        let url = format!(
            "http://localhost:{}/health",
            server.server_addr().to_ip().unwrap().port()
        );
        let responder = std::thread::spawn(move || {
            if let Some(r) = server.recv_timeout(TIME).unwrap() {
                assert_eq!(r.url(), "/health");
                r.respond(
                    tiny_http::Response::from_string("private body")
                        .with_status_code(302)
                        .with_header(tiny_http::Header::from_bytes("Location", "/other").unwrap()),
                )
                .unwrap();
            }
        });
        assert!(health("check it", &url).is_err());
        assert!(health(&format!("> {url}"), &url).is_err());
        for bad in [
            "http://localhost.example/",
            "http://user@localhost/",
            "http://localhost/a?x",
            "http://127.0.0.1/../",
        ] {
            assert!(health(bad, bad).is_err());
        }
        let status = health(&format!("check {url}"), &url).unwrap();
        assert_eq!(status["status"], 302);
        assert!(!status.to_string().contains("private"));
        responder.join().unwrap();
    }
    #[test]
    fn inventory_is_projected_before_returning_it() {
        let data = json!([
            {"Names":["/my-app"],"Id":"a".repeat(64),"State":"running","Status":"Up","Command":"private"},
            {"Names":["/ezharness-gateway"],"Id":"b".repeat(64)},
            {"Names":["/other"],"Id":"invalid"}
        ]);
        let rows = container_rows(&data).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["name"], "my-app");
        assert!(!rows[0].to_string().contains("private"));
        let path = OwnedObjectPath::try_from("/").unwrap();
        let rows = unit_rows(
            [
                "my-app.service",
                "my-app.timer",
                "ezharness-gateway.service",
            ]
            .into_iter()
            .map(|name| {
                (
                    name.into(),
                    "private".into(),
                    "loaded".into(),
                    "failed".into(),
                    "failed".into(),
                    String::new(),
                    path.clone(),
                    0,
                    String::new(),
                    path.clone(),
                )
            })
            .collect(),
        );
        assert_eq!(
            rows,
            vec![json!({"name":"my-app.service","state":"failed","substate":"failed"})]
        );
    }

    #[test]
    fn log_privacy() {
        let input = [
            "error upstream refused",
            r#"{"level":"error","context":{"message":"connection refused","p\u0061ssword":"example"}}"#,
            "error ghp_example",
            "error sk-test-example",
            "error Q7aZ9pR4uT2k",
            "error pаssword example",
            "error p a s s w d example",
            "error %70%77%64 example",
            "error cHdkOmFiYw==",
            "-----END PRIVATE KEY-----",
            "error hidden",
            "-----BEGIN PRIVATE KEY-----",
            "error hidden too",
            "password:",
            "error upstream refused",
        ];
        let result = logs(input.into_iter().map(str::to_owned));
        assert_eq!(
            result["untrusted_error_excerpts"],
            json!({"error upstream refused":2,"error connection refused":1})
        );
    }

    #[test]
    fn narrow_operations() {
        for bad in [
            "*.service",
            "ezharness-gateway.service",
            "../x.service",
            "--all",
            "x.timer",
            "a.service b.service",
        ] {
            assert!(!eligible(bad, false))
        }
        assert!(eligible("example.service", false));
        assert!(!eligible("a/b", true));
        let v = logs(
            [
                "error unavailable",
                "error unavailable",
                "error authorization",
                "warning password",
            ]
            .into_iter()
            .map(str::to_string),
        );
        assert_eq!(
            v["untrusted_error_excerpts"],
            json!({"error unavailable":2})
        );
        for cmd in [
            "true; sudo -n true",
            "env sh -c 'systemctl --user restart example'",
            "docker container stop example",
            "run0 id",
            "true && /usr/bin/doas true",
        ] {
            assert!(shell::admin_command(cmd), "{cmd}");
        }
        for cmd in ["docker ps", "echo sudo", "systemctl --user status example"] {
            assert!(!shell::admin_command(cmd))
        }
    }

    #[test]
    fn admin_grants_are_scoped() {
        use std::sync::atomic::Ordering;
        let (rt, mut ctl, base) = super::super::tests::test_rt("host-gate");
        ctl.host_ui = true;
        ctl.user_answers.store(false, Ordering::Relaxed);
        let cfg = crate::config::AiConfig::default();
        let (tx, rx) = mpsc::channel();
        let ctx = ToolCtx {
            rt: &rt,
            cfg: &cfg,
            ctl: &ctl,
            tx: &tx,
            call_id: "host",
            depth: 0,
            interactive: true,
            plugins: &[],
        };
        let respond = std::thread::spawn(move || {
            for choice in [
                Decision::Yes,
                Decision::Always,
                Decision::No(None),
                Decision::No(None),
            ] {
                loop {
                    if let Ev::Ask(a) = rx.recv_timeout(TIME).unwrap() {
                        assert_eq!(a.title, ADMIN);
                        assert!(a.turn.is_none());
                        a.reply.send(choice).unwrap();
                        break;
                    }
                }
            }
        });
        authorize(&ctx, "Start user example.service".into()).unwrap();
        assert!(!ctl.admin());
        authorize(&ctx, "Stop docker example".into()).unwrap();
        assert!(ctl.admin());
        authorize(&ctx, "Restart system another.service".into()).unwrap();
        assert!(ctl.permissions_now().contains("restarts"));
        let cmd = "sudo -n true";
        let a = shell::assess(cmd);
        assert!(
            gate(
                &ctx,
                Action::Shell {
                    command: cmd,
                    a: &a
                }
            )
            .is_err()
        );
        ctl.permissions("off", "/permissions");
        assert!(!ctl.admin());
        assert!(authorize(&ctx, "again".into()).is_err());
        respond.join().unwrap();
        assert!(!host_enabled(&ctl, false, 0) && !host_enabled(&ctl, true, 1));
        lock(&ctl.always).insert("host_admin".into());
        ctl.set_full(true);
        assert!(!ctl.admin());
        assert!(
            gate(
                &ctx,
                Action::Shell {
                    command: cmd,
                    a: &a
                }
            )
            .is_ok()
        );
        ctl.set_full(false);
        ctl.set_mode(Mode::Plan);
        assert!(authorize(&ctx, "start".into()).is_err());
        lock(&ctl.always).insert("host_admin".into());
        assert!(
            operation(&ctx, "host_admin", &json!({}))
                .unwrap_err()
                .contains("unavailable")
        );
        ctl.reset_session("next", vec![]);
        assert!(!ctl.admin());
        std::fs::remove_dir_all(base).unwrap();
    }
}
