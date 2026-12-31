//! Fixed host operations. No shell, caller-selected socket or generic API.
use super::*;
use reqwest::blocking::Client;
use std::collections::HashMap;
use std::io::Read;
use zbus::{
    blocking::{Connection, Proxy, connection::Builder},
    zvariant::{self, OwnedObjectPath, OwnedValue},
};

type ResultOf<T> = Result<T, String>;
const TIME: Duration = Duration::from_secs(5);
const DOCKER: &str = "/var/run/docker.sock";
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

fn client(socket: Option<&str>, wait: Duration) -> ResultOf<Client> {
    let mut b = Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(wait);
    if let Some(socket) = socket {
        b = b.unix_socket(socket);
    }
    b.build().map_err(|_| "HTTP client unavailable".into())
}

fn health(text: &str, url: &str) -> ResultOf<Value> {
    let exact = text
        .lines()
        .filter(|l| !l.trim_start().starts_with('>'))
        .flat_map(str::split_whitespace)
        .any(|word| {
            let word = word.trim_matches(['`', '"', '\'', '<', '>', '(', ')', '*']);
            // The end of a sentence isn't part of the address, unless it was asked for as it is.
            word == url || word.trim_end_matches(['.', ',', ';', ':', '!', '?', '`', '"', '\'', '>', ')', '*']) == url
        });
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
    // Some servers only listen on one of the two addresses that localhost has.
    let addresses = match url.strip_prefix("http://localhost") {
        Some(rest) => vec![format!("http://127.0.0.1{rest}"), format!("http://[::1]{rest}")],
        None => vec![url.to_string()],
    };
    let client = client(None, TIME)?;
    let start = Instant::now();
    for address in addresses {
        match client.get(address).send() {
            Ok(r) => return Ok(json!({"status":r.status().as_u16(),"milliseconds":start.elapsed().as_millis()})),
            Err(e) if e.is_connect() => {}
            Err(_) => break,
        }
    }
    Err("Local endpoint unavailable or timed out".into())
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
    let found = filter::excerpts(lines);
    let mut withheld = found.withheld;
    for (i, line) in found.excerpts.into_iter().enumerate() {
        size += line.len();
        if i >= 50 || size > 8192 {
            withheld += 1;
            continue;
        }
        *counts.entry(line).or_insert(0) += 1;
    }
    // Without these, no excerpts looks the same as no errors.
    json!({"untrusted_error_excerpts":counts,"minutes":30,"lines_read":found.read,"possible_errors_withheld":withheld})
}

/// How the owner reads the log themselves, with nothing left out. The name has
/// passed `eligible`, so it needs no quotes.
fn whole_log(scope: &str, target: &str) -> String {
    match scope {
        "docker" => format!("docker logs --since 30m {target}"),
        "user" => format!("journalctl --user -u {target} --since -30min"),
        _ => format!("journalctl -u {target} --since -30min"),
    }
}

/// With what to tell the owner, as the excerpts can leave out what matters.
fn with_command(mut found: Value, scope: &str, target: &str) -> Value {
    found["for_the_user_to_run"] = whole_log(scope, target).into();
    found
}

fn since() -> u64 {
    SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_sub(1800)
}

/// Did Docker finish this change in time? It goes on with it either way.
fn change_container(socket: &str, path: &str, wait: Duration) -> ResultOf<bool> {
    let sent = client(Some(socket), wait)?
        .post(format!("http://localhost{path}"))
        .send();
    match sent.and_then(|r| r.error_for_status()) {
        Ok(_) => Ok(true),
        Err(e) if e.is_timeout() => Ok(false),
        Err(_) => Err(
            "Docker unavailable, access denied or action failed. Check state before retrying."
                .into(),
        ),
    }
}

/// Docker only answers a stop or restart once the container has ended. It
/// gives it this long, 10 seconds unless the container says otherwise.
fn stop_wait(container: &Value) -> Duration {
    let grace = match container["Config"]["StopTimeout"].as_i64() {
        // Forever.
        Some(n) if n < 0 => 120,
        Some(n) => n as u64,
        None => 10,
    };
    Duration::from_secs((grace + 20).min(120))
}

fn docker(path: &str) -> ResultOf<Vec<u8>> {
    let mut data = vec![];
    client(Some(DOCKER), TIME)?
        .get(format!("http://localhost{path}"))
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|_| "Docker unavailable or access denied")?
        .take(4_194_305)
        .read_to_end(&mut data)
        .map_err(|_| "Docker response incomplete")?;
    if data.len() > 4_194_304 {
        return Err("Docker response too large".into());
    }
    Ok(data)
}
fn get(path: &str) -> ResultOf<Value> {
    serde_json::from_slice(&docker(path)?).map_err(|_| "Invalid Docker response".into())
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
    // systemd forgets a stopped service that isn't enabled, and GetUnit only
    // finds what it has in memory. This reads the service's file again.
    let path: OwnedObjectPath = manager(bus)?
        .call("LoadUnit", &(name,))
        .map_err(|_| "Use an existing service, such as one from list")?;
    let u = Proxy::new(bus, MANAGER, path.as_str(), UNIT).map_err(|_| "Service unavailable")?;
    if u.get_property::<String>("Id").as_deref() != Ok(name)
        || u.get_property::<String>("LoadState").as_deref() != Ok("loaded")
    {
        return Err("Use an existing service's canonical name".into());
    }
    drop(u);
    Ok(path)
}

/// All the text in a value from systemd.
fn texts(v: &zvariant::Value, out: &mut Vec<String>) {
    use zvariant::Value as V;
    match v {
        V::Str(s) => out.push(s.to_string()),
        V::Value(v) => texts(v, out),
        V::Array(a) => a.iter().for_each(|v| texts(v, out)),
        V::Structure(s) => s.fields().iter().for_each(|v| texts(v, out)),
        _ => {}
    }
}

/// What a service runs, and where that's written down.
fn runs(bus: &Connection, path: &str) -> ResultOf<Vec<String>> {
    let mut out = vec![];
    for (interface, keys) in [
        (
            SERVICE,
            &["Exec", "WorkingDirectory", "RootDirectory", "RootImage", "EnvironmentFiles"][..],
        ),
        (UNIT, &["FragmentPath", "DropInPaths", "SourcePath"][..]),
    ] {
        let all: HashMap<String, OwnedValue> =
            Proxy::new(bus, MANAGER, path, "org.freedesktop.DBus.Properties")
                .and_then(|p| p.call("GetAll", &(interface,)))
                .map_err(|_| "Service settings unavailable")?;
        for (name, value) in &all {
            if keys.iter().any(|k| name.starts_with(k)) {
                texts(value, &mut out);
            }
        }
    }
    Ok(out)
}

/// The folders on the host that a container sees.
fn mounts(container: &Value) -> Vec<String> {
    let all = container["Mounts"].as_array().into_iter().flatten();
    all.filter_map(|m| m["Source"].as_str().map(str::to_owned))
        .collect()
}

/// Where the agent can write without asking.
fn writable(ctx: &ToolCtx) -> Vec<PathBuf> {
    let paths = &ctx.rt.paths;
    [paths.root.clone(), paths.scratch(), paths.skills_project()]
        .into_iter()
        .chain(ctx.rt.jail.folders().0.iter().cloned())
        .flat_map(|p| [p.real().ok(), Some(p)])
        .flatten()
        .collect()
}

/// Does any of this name something in these folders? `around`: or a folder
/// that they're in.
fn reaches(texts: &[String], folders: &[PathBuf], around: bool) -> bool {
    texts.iter().any(|text| {
        let words = text.split(|c: char| c.is_whitespace() || "\"'`=:;,()&|<>".contains(c));
        // Whole, too: a path can have spaces in it.
        words.chain([text.as_str()]).any(|w| {
            let named = Path::new(w);
            if !named.is_absolute() {
                return false;
            }
            // The program can be a link to one of the agent's files.
            [Some(named.to_path_buf()), named.real().ok()]
                .into_iter()
                .flatten()
                .any(|p| {
                    folders
                        .iter()
                        .any(|f| p.starts_with(f) || around && f.starts_with(&p))
                })
        }) || folders.iter().any(|f| {
            let f = f.to_string_lossy();
            f.contains(char::is_whitespace) && text.contains(&*f)
        })
    })
}

/// What makes a computer reachable, by service name.
const REACH: &[&str] = &[
    "ssh", "sshd", "openssh", "dropbear", "docker", "containerd", "podman", "dbus", "logind", "network", "networkd", "networking",
    "networkmanager", "resolved", "dhcpcd", "wpa_supplicant", "iwd", "netplan", "nftables", "iptables", "ufw", "firewalld",
];
/// The same, for what also runs in a container: proxies, tunnels and chat servers.
const FRONT: &[&str] = &[
    "traefik", "caddy", "haproxy", "cloudflared", "tailscale", "tailscaled", "wg", "wireguard", "openvpn", "zerotier", "synapse",
    "dendrite", "conduit", "conduwuit", "continuwuity", "tuwunel",
];

/// Can the owner lose the way in, or the chat they'd put it right from?
/// `image`: a container's, as its name can be anything.
fn lifeline(name: &str, image: Option<&str>) -> bool {
    let has = |text: &str, list: &[&str]| {
        text.to_ascii_lowercase().split(['-', '.', '@', ':']).any(|w| list.contains(&w))
    };
    match image {
        Some(image) => {
            let image = image.split('@').next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
            has(name, FRONT) || has(image.split(':').next().unwrap_or_default(), FRONT)
        }
        // `user@1000.service` runs all of an account's services, ezharness too.
        None => has(name, REACH) || has(name, FRONT) || name.starts_with("user@"),
    }
}

/// `own_code`: it runs something that the agent can change, so a yes for the
/// session would let the agent run what it likes outside the sandbox.
/// `lifeline`: it can lock the owner out. Both ask every time.
fn authorize(ctx: &ToolCtx, body: String, own_code: bool, lifeline: bool) -> ResultOf<()> {
    let every_time = own_code || lifeline;
    let uncertain = lock(&ctx.ctl.cut_off)
        .iter()
        .any(|c| c["name"] == "host_admin");
    if !uncertain && !every_time && ctx.ctl.admin() {
        return Ok(());
    }
    let why = if uncertain {
        "Previous outcome uncertain. Verify state before approving another action."
    } else {
        "This may interrupt service."
    };
    let mut why = why.to_string();
    if lifeline {
        why.push_str(" You could lose your connection to this computer, or this chat. Have another way in.");
    }
    if own_code {
        why.push_str(" It uses files that I can change, and runs outside the sandbox with its own rights. Check them first.");
    }
    if every_time {
        why.push_str(" This asks every time.");
    }
    ask(
        ctx,
        Deed::other(ADMIN, &body, Rule::Never(why.clone())),
        gate::Prompt::Admin,
        body,
        why,
        vec![],
        (!every_time).then(|| {
            (
                "host_admin".into(),
                "Allow service and container starts, stops and restarts this session, except those that could lock you out or use files I can change"
                    .into(),
            )
        }),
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
    if admin && ctx.ctl.mode() == Mode::Plan {
        return Err("refused: plan mode is read-only. Put this change in your plan, and show it with exit_plan when it's ready.".into());
    }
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
            let about = get(&format!("{root}/json"))?;
            let front = lifeline(target, Some(about["Config"]["Image"].as_str().unwrap_or_default()));
            authorize(ctx, prompt, reaches(&mounts(&about), &writable(ctx), true), front)?;
            if container(target)? != id || !allowed() {
                return Err("Target or approval changed".into());
            }
            let (path, wait) = (format!("{root}/{action}"), stop_wait(&about));
            let done = crate::rt::unless_stopped(&ctx.ctl.cancel, move || {
                change_container(DOCKER, &path, wait)
            })
            .ok_or("Stopped waiting. Docker may still carry it out, so check state.")?
            .map_err(|e| {
                ctx.ctl.revoke_admin();
                format!("{e} Manual command: docker {action} {target}")
            })?;
            return Ok(if done {
                json!({"requested":action,"verify":target})
            } else {
                json!({"requested":action,"verify":target,"note":format!("Docker accepted it, but hadn't finished after {} seconds. Check state before you try again.",wait.as_secs())})
            });
        }
        if check == "logs" {
            let bytes = docker(
                &format!("{root}/logs?stderr=1&stdout=1&tail=500&since={}", since()),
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
            let found = logs(
                String::from_utf8_lossy(&plain)
                    .lines()
                    .rev()
                    .map(str::to_owned),
            );
            return Ok(with_command(found, scope, target));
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
        return journal_logs(target, user).map(|found| with_command(found, scope, target));
    }
    let u = Proxy::new(&b, MANAGER, path.as_str(), UNIT).map_err(|_| "Service unavailable")?;
    if admin {
        // Ask every time when it's not known what it runs.
        let own_code =
            runs(&b, path.as_str()).map_or(true, |r| reaches(&r, &writable(ctx), false));
        authorize(ctx, prompt, own_code, lifeline(target, None))?;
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

/// What to look for in the journal: any of these groups, with all that's in it.
/// The second is what systemd itself says about the service, such as that it
/// failed or was killed. Only what comes from systemd counts, as any program
/// can write such a field.
fn journal_filters(target: &str, user: bool, uid: u32) -> [Vec<String>; 2] {
    if user {
        let me = format!("_UID={uid}");
        [
            vec![format!("_SYSTEMD_USER_UNIT={target}"), me.clone()],
            vec![format!("USER_UNIT={target}"), "_COMM=systemd".into(), me],
        ]
    } else {
        [
            vec![format!("_SYSTEMD_UNIT={target}")],
            vec![format!("UNIT={target}"), "_PID=1".into()],
        ]
    }
}

/// Can this account read the journal? Opening it works either way, and then
/// it just looks empty.
fn journal_readable(folders: &[PathBuf], user: Option<u32>) -> bool {
    let names = [
        Some("system.journal".to_owned()),
        user.map(|uid| format!("user-{uid}.journal")),
    ];
    folders
        .iter()
        .any(|f| names.iter().flatten().any(|n| std::fs::File::open(f.join(n)).is_ok()))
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
        let or = lib
            .get::<unsafe extern "C" fn(Journal) -> i32>(b"sd_journal_add_disjunction")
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
            let uid = libc::geteuid();
            for group in journal_filters(target, user, uid) {
                for filter in group {
                    let value = CString::new(filter).map_err(|_| unavailable)?;
                    if add(j, value.as_ptr().cast(), 0) < 0 {
                        return Err(unavailable.into());
                    }
                }
                if or(j) < 0 {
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
                    && len >= 8
                {
                    let bytes = std::slice::from_raw_parts(data.cast::<u8>(), len);
                    lines.push(String::from_utf8_lossy(&bytes[8..]).into_owned());
                }
            }
            let machine = std::fs::read_to_string("/etc/machine-id").unwrap_or_default();
            let folders = ["/var/log/journal", "/run/log/journal"]
                .map(|f| Path::new(f).join(machine.trim()));
            let readable = journal_readable(&folders, user.then_some(uid));
            if !readable && lines.is_empty() {
                let command = whole_log(if user { "user" } else { "system" }, target);
                return Err(format!("This account can't read the journal, so errors may be missing. The user can add it to the systemd-journal group, or run this themselves: sudo {command}"));
            }
            let mut found = logs(lines.into_iter());
            if !readable {
                found["incomplete"] = "This account can't read the whole journal.".into();
            }
            Ok(found)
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
    fn health_takes_the_address_out_of_a_sentence() {
        let Ok(server) = tiny_http::Server::http("[::1]:0") else {
            eprintln!("skipping: no IPv6 here");
            return;
        };
        let port = server.server_addr().to_ip().unwrap().port();
        let url = format!("http://localhost:{port}/health");
        std::thread::spawn(move || {
            for r in server.incoming_requests() {
                let _ = r.respond(tiny_http::Response::empty(204));
            }
        });
        // It only listens on the IPv6 address.
        for said in [format!("Check {url}."), format!("Is it up ({url})?"), format!("`{url}`, please"), format!("**{url}**!")] {
            assert_eq!(health(&said, &url).unwrap()["status"], 204, "{said}");
        }
        assert!(health(&format!("check {url}/more."), &url).is_err());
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
    fn no_excerpts_isnt_no_errors() {
        let look = |lines: &[&str]| logs(lines.iter().map(|s| s.to_string()));
        let quiet = look(&["started", "listening"]);
        assert!(quiet["lines_read"] == 2 && quiet["possible_errors_withheld"] == 0, "{quiet}");
        let hidden = look(&["authentication failed for user", "started", "error unavailable"]);
        assert!(hidden["lines_read"] == 3 && hidden["possible_errors_withheld"] == 1, "{hidden}");
        // What there's no room for counts, too.
        assert_eq!(look(&["error unavailable"; 60])["possible_errors_withheld"], 10);
        assert_eq!(look(&[])["lines_read"], 0);

        let folder = std::env::temp_dir().join(format!("ezh-journal-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let at = [folder.clone()];
        assert!(!journal_readable(&at, None));
        std::fs::write(folder.join("user-7.journal"), "").unwrap();
        assert!(!journal_readable(&at, None) && !journal_readable(&at, Some(8)));
        assert!(journal_readable(&at, Some(7)));
        std::fs::write(folder.join("system.journal"), "").unwrap();
        assert!(journal_readable(&at, None));
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn logs_say_how_to_read_all_of_them() {
        for (scope, target, command) in [
            ("system", "my-app.service", "journalctl -u my-app.service --since -30min"),
            ("user", "my-app@1.service", "journalctl --user -u my-app@1.service --since -30min"),
            ("docker", "my-app", "docker logs --since 30m my-app"),
        ] {
            let found = with_command(logs(["authentication failed".to_owned()].into_iter()), scope, target);
            assert_eq!(found["for_the_user_to_run"], command);
            assert_eq!(found["possible_errors_withheld"], 1);
        }
    }

    #[test]
    fn logs_have_what_systemd_says_about_a_service() {
        let [own, manager] = journal_filters("a.service", false, 7);
        assert_eq!(own, ["_SYSTEMD_UNIT=a.service"]);
        assert_eq!(manager, ["UNIT=a.service", "_PID=1"]);
        for group in journal_filters("a.service", true, 7) {
            assert!(group.contains(&"_UID=7".into()) && group[0].contains("USER_UNIT=a.service"));
        }
        let found = logs(["my-app.service: Failed with result 'oom-kill'."].map(str::to_owned).into_iter());
        assert!(found["untrusted_error_excerpts"].to_string().contains("oom-kill"), "{found}");
    }

    #[test]
    fn a_slow_container_isnt_a_failure() {
        use std::io::Write;
        use std::os::unix::net::UnixListener;
        let ten = Duration::from_secs(10);
        assert!(stop_wait(&json!({"Config":{"StopTimeout":null}})) > ten);
        assert!(stop_wait(&json!({"Config":{"StopTimeout":60}})) > ten * 6);
        for forever in [-1, 100_000] {
            assert_eq!(stop_wait(&json!({"Config":{"StopTimeout":forever}})), ten * 12);
        }
        let path = std::env::temp_dir().join(format!("ezh-docker-{}.sock", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let mut open = vec![];
            for reply in [Some("204 No Content"), Some("500 Error"), None] {
                let (mut s, _) = listener.accept().unwrap();
                let _ = s.read(&mut [0; 1024]).unwrap();
                if let Some(status) = reply {
                    write!(s, "HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n").unwrap();
                }
                open.push(s);
            }
            open
        });
        let go = |wait| change_container(path.to_str().unwrap(), "/containers/x/stop", wait);
        assert_eq!(go(TIME), Ok(true));
        assert!(go(TIME).is_err());
        assert_eq!(go(Duration::from_millis(300)), Ok(false), "still at it");
        server.join().unwrap();
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn what_the_agent_can_change_is_seen() {
        let base = std::env::temp_dir().join(format!("ezh-reach-{}", std::process::id()));
        let (ws, bin) = (base.join("ws"), base.join("bin"));
        std::fs::create_dir_all(&ws).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(ws.join("run"), "").unwrap();
        std::os::unix::fs::symlink(ws.join("run"), bin.join("app")).unwrap();
        let (ws, bin) = (ws.real().unwrap(), bin.real().unwrap());
        let folders = [ws.clone(), PathBuf::from("/srv/my work")];
        let sees = |text: String| reaches(&[text], &folders, false);
        let ws = ws.display();
        for text in [
            format!("{ws}/server.py"),
            format!("cd {ws} && ./run"),
            format!("--config={ws}/a.toml"),
            format!("{}/app", bin.display()),
            "/srv/my work/run".into(),
            "sh -c '/srv/my work/run'".into(),
        ] {
            assert!(sees(text.clone()), "{text}");
        }
        for text in ["/usr/sbin/cron".into(), format!("{ws}-other/run"), "-f".into(), String::new(), "/".into()] {
            assert!(!sees(text.clone()), "{text}");
        }
        // A container that sees all of the disk sees the workspace.
        let host = mounts(&json!({"Mounts":[{"Type":"bind","Source":"/"}]}));
        assert!(reaches(&host, &folders, true));
        assert!(!reaches(&mounts(&json!({"Mounts":[{"Source":"/etc/nginx"}]})), &folders, true));
        std::fs::remove_dir_all(base).unwrap();
    }

    /// Reads from this computer's systemd, if there is one. It changes nothing.
    #[test]
    fn a_service_that_isnt_in_memory_is_found() {
        let Ok(bus) = bus(false) else { return };
        let Ok(files) = manager(&bus).and_then(|m| {
            m.call::<_, _, Vec<(String, String)>>("ListUnitFiles", &())
                .map_err(|e| e.to_string())
        }) else {
            return;
        };
        let names = files.iter().filter(|f| f.1 == "disabled").filter_map(|f| f.0.rsplit('/').next());
        let forgotten = names.filter(|n| eligible(n, false) && !n.contains('@')).find(|n| {
            manager(&bus).unwrap().call::<_, _, OwnedObjectPath>("GetUnit", n).is_err()
        });
        if let Some(name) = forgotten {
            let path = unit(&bus, name).unwrap();
            assert!(!runs(&bus, path.as_str()).unwrap().is_empty(), "{name}");
        }
        assert!(unit(&bus, "ezh-no-such-thing.service").is_err());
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
    fn what_could_lock_the_owner_out_is_known() {
        for name in [
            "ssh.service", "sshd.service", "ssh@1.service", "docker.service", "containerd.service", "NetworkManager.service", "networking.service",
            "systemd-networkd.service", "systemd-resolved.service", "systemd-logind.service", "ufw.service", "wg-quick@wg0.service",
            "tailscaled.service", "traefik.service", "wpa_supplicant.service", "matrix-synapse.service", "user@1000.service",
        ] {
            assert!(lifeline(name, None), "{name}");
        }
        for name in ["my-app.service", "nginx.service", "cron.service", "user-sync.service", "sshfs-backup.service", "dockerize.service"] {
            assert!(!lifeline(name, None), "{name}");
        }
        for (name, image) in [
            ("traefik", ""), ("proxy", "traefik:latest"), ("proxy", "docker.io/library/traefik:v3@sha256:00"), ("edge", "localhost:5000/caddy"),
            ("wg-easy", "ghcr.io/wg-easy/wg-easy:15"), ("continuwuity-homeserver-1", "x"), ("chat", "matrixdotorg/synapse"),
        ] {
            assert!(lifeline(name, Some(image)), "{name} {image}");
        }
        for (name, image) in [("whoami", "traefik/whoami:latest"), ("mailserver", "mailserver/docker-mailserver:latest"), ("site", "nginx:1.27"), ("site", "acme/site:caddy")] {
            assert!(!lifeline(name, Some(image)), "{name} {image}");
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
                Decision::Yes,
                Decision::Yes,
                Decision::No(None),
                Decision::No(None),
            ] {
                loop {
                    if let Ev::Ask(a) = rx.recv_timeout(TIME).unwrap() {
                        assert_eq!(a.title, ADMIN);
                        assert!(a.turn.is_none());
                        assert_eq!(a.always.is_none(), ["mine", "ssh", "sudo"].iter().any(|w| a.body.contains(w)), "{}", a.body);
                        assert_eq!(a.reason.contains("lose your connection"), a.body.contains("ssh"), "{}", a.reason);
                        a.reply.send(choice).unwrap();
                        break;
                    }
                }
            }
        });
        authorize(&ctx, "Start user example.service".into(), false, false).unwrap();
        assert!(!ctl.admin());
        authorize(&ctx, "Stop docker example".into(), false, false).unwrap();
        assert!(ctl.admin());
        authorize(&ctx, "Restart system another.service".into(), false, false).unwrap();
        // Not for what the agent can change: that asks again, only for once.
        authorize(&ctx, "Restart user mine.service".into(), true, false).unwrap();
        // Nor for what can lock the owner out.
        authorize(&ctx, "Restart system ssh.service".into(), false, true).unwrap();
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
        assert!(authorize(&ctx, "again".into(), false, false).is_err());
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
        assert!(authorize(&ctx, "start".into(), false, false).is_err());
        lock(&ctl.always).insert("host_admin".into());
        assert!(
            operation(&ctx, "host_admin", &json!({}))
                .unwrap_err()
                .contains("plan mode")
        );
        ctl.reset_session("next", vec![]);
        assert!(!ctl.admin());
        std::fs::remove_dir_all(base).unwrap();
    }
}
