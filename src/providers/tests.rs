use super::*;
use crate::native_memory::share::tests::{reference, turn};
use crate::native_memory::tests::Home;
use crate::session::Meta;
use std::path::Path;

fn never() -> AtomicBool {
    AtomicBool::new(false)
}

/// A plugin in `home` with this memory program, enabled, and the sandbox, if
/// bubblewrap works here.
fn enabled(p: &Paths, name: &str, files: &[(&str, &str)]) -> Option<(Vec<Plugin>, Sandbox)> {
    let dir = p.home.join("plugins").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in files {
        std::fs::write(dir.join(file), text).unwrap();
        let mode = if text.starts_with("#!") { 0o755 } else { 0o644 };
        crate::os::set_mode(dir.join(file), mode).unwrap();
    }
    crate::plugins::tests::approve_for_test(&p.home, name);
    let (plugins, off) = crate::plugins::Registry::new(&p.home, &p.root);
    assert!(off.is_empty(), "{off:?}");
    let sandbox = Sandbox::detect(crate::config::SandboxPref::Bwrap, &p.root, &p.tool_cache(), &[], &[], true);
    (sandbox.backend == crate::sandbox::Backend::Bwrap).then(|| (plugins.current().to_vec(), sandbox))
}

const NOTEBOOK: &[(&str, &str)] = &[("plugin.json", include_str!("../../tests/notebook/plugin.json")), ("memory.py", include_str!("../../tests/notebook/memory.py"))];

/// A memory plugin that keeps each request in /data and answers what's in
/// /data/answer.json, or fails as /data/fail says.
fn scripted(access: &str) -> Vec<(&'static str, String)> {
    vec![
        ("plugin.json", json!({"name": "scripted", "description": "Answers what it's told to", "memory": {"run": "memory.sh", "access": access, "timeout": 10}}).to_string()),
        ("memory.sh", "#!/bin/sh\ncat >> /data/requests.jsonl; echo >> /data/requests.jsonl\nif [ -f /data/fail ]; then cat /data/fail >&2; exit 3; fi\n[ -f /data/answer.json ] && cat /data/answer.json\nexit 0\n".into()),
    ]
}

fn requests(p: &Paths, plugin: &str) -> Vec<Value> {
    let file = p.home.join("plugin-data").join(plugin).join(".memory/requests.jsonl");
    std::fs::read_to_string(file).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()).map(|l| serde_json::from_str(l).unwrap()).collect()
}

fn data(p: &Paths, plugin: &str, file: &str, text: &str) {
    let dir = p.home.join("plugin-data").join(plugin).join(".memory");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), text).unwrap();
}

fn texts(export: &str) -> Vec<String> {
    export.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()["text"].as_str().unwrap().to_string()).collect()
}

#[test]
fn recall_shows_what_it_found_by_reference() {
    let evidence = "Historical memory evidence (dated, may be outdated):\n\
        12#5 [user; 2026-12-01 10:00] \"My dog is Rex\"\n  12#6 [assistant; 2026-12-01 10:01] \"Noted.\"\n\
        claim 3 · 40#1 [2026-11-02 09:00; corrected by the user] \"Lives in Ipoh\"\n\
        Not 7#7 a reference, nor #3, nor 4#.\n";
    let mut found: Vec<String> = shown(evidence).into_iter().collect();
    found.sort();
    assert_eq!(found, ["12#5", "12#6", "40#1"]);
}

#[test]
fn notes_come_up_only_when_they_may_and_add_something() {
    let home = Home::new();
    let p = home.workspace("ws");
    let mut chat = Meta::new("chat");
    let s = turn(&p, &mut chat, &[("user", "My dog is called Rex."), ("assistant", "Rex, noted.")], true, true);
    turn(&p, &mut chat, &[("user", "My cat is called Tom.")], true, true);
    let mut room = Meta::new("room");
    room.audience = "matrix-room".into();
    turn(&p, &mut room, &[("user", "In a room.")], true, true);
    let mut now = Meta::new("now");
    let current = turn(&p, &mut now, &[("user", "Right now.")], true, false);
    turn(&p, &mut chat, &[("user", "Forget me.")], true, true);
    let (dog, cat, rex, in_room, right_now, gone) = (reference(&p, "My dog is called Rex."), reference(&p, "My cat is called Tom."), reference(&p, "Rex, noted."), reference(&p, "In a room."), reference(&p, "Right now."), reference(&p, "Forget me."));
    store::maintenance(&p, &["forget".into(), gone.clone()], false).unwrap();
    let note = |text: &str, refs: &[&String]| json!({"text": text, "references": refs});
    let answers = vec![
        ("one".to_string(), Ok(json!({"memories": [
            note("The dog is Rex", &[&dog]),
            note("The cat is Tom", &[&cat]),
            note("the CAT is tom!", &[&cat]),
            note("Something from a room", &[&in_room]),
            note("Half from a room", &[&cat, &in_room]),
            note("Rests on nothing", &[]),
            note("Forgotten", &[&gone]),
            note("Said just now", &[&right_now]),
            note("Not a message", &[&"999#9".to_string()]),
            note("Both pets", &[&dog, &rex, &cat]),
            {"text": "  ", "references": [cat]},
        ]}))),
        ("two".to_string(), Err("timed out after 5s".to_string())),
        ("three".to_string(), Ok(json!({"nothing": true}))),
    ];
    let shown: HashSet<String> = [dog.clone(), rex.clone()].into();
    let (recalled, problems) = sift(&p, answers, None, (None, None), Some(current), &shown, 8, 3000);
    assert_eq!(recalled.len(), 1);
    let notes: Vec<(&str, Vec<String>)> = recalled[0].notes.iter().map(|n| (n.text.as_str(), n.references.clone())).collect();
    assert_eq!(notes, [("The cat is Tom", vec![cat.clone()]), ("Both pets", vec![dog.clone(), rex.clone(), cat.clone()])]);
    assert!(recalled[0].notes.iter().all(|n| n.at > 0));
    assert_eq!(problems, ["the memory plugin two didn't recall anything: timed out after 5s", "the memory plugin three answered without a list of `memories`"]);
    let block = recalled[0].block();
    assert!(block.starts_with("Notes of the memory plugin one, each with the messages it rests on:\n- \"The cat is Tom\" ["), "{block}");
    assert!(block.contains(&format!("[{cat}; ")) && block.lines().count() == 3, "{block}");
    let _ = s;

    // Its share of the room.
    let many: Vec<Value> = (0..20).map(|n| note(&format!("{n} {}", "word ".repeat(100)), &[&cat])).collect();
    let (recalled, _) = sift(&p, vec![("one".into(), Ok(json!({"memories": many})))], None, (None, None), None, &HashSet::new(), 8, 3000);
    let count = recalled[0].notes.len();
    assert!((5..=7).contains(&count) && recalled[0].notes.iter().all(|n| n.text.chars().count() <= NOTE + 1), "{count}");
}

#[test]
fn a_memory_plugin_is_given_turns_and_told_what_was_forgotten() {
    let home = Home::new();
    let p = home.workspace("ws");
    let mut chat = Meta::new("chat");
    turn(&p, &mut chat, &[("user", "My dog is called Rex."), ("assistant", "Rex, noted.")], true, true);
    turn(&p, &mut chat, &[("user", "My cat is called Tom."), ("assistant", "Tom, noted.")], true, true);
    let mut room = Meta::new("room");
    room.audience = "matrix-room".into();
    turn(&p, &mut room, &[("user", "Someone else's secret.")], true, true);
    let Some((plugins, sandbox)) = enabled(&p, "notebook", NOTEBOOK) else { return };
    let h = Host { paths: &p, sandbox: &sandbox, run_commands: true, web: true };
    let export = || cli(&h, &plugins, &["notebook".into(), "export".into()]).unwrap();

    assert_eq!(sync(&h, &plugins, true, true, &never()), ["memory plugin notebook: gave it 2 turn(s)"]);
    assert_eq!(texts(&export()), ["My dog is called Rex.", "My cat is called Tom."]);
    assert!(export().lines().all(|l| l.contains("\"can_come_up\":true")));
    // Nothing new: nothing to give.
    assert_eq!(sync(&h, &plugins, true, true, &never()), ["memory plugin notebook: gave it 0 turn(s)"]);
    assert!(status(&p, &plugins).contains("Memory plugin notebook: 2 turn(s) given, about 0 waiting"), "{}", status(&p, &plugins));

    // What's forgotten, it forgets.
    let tom = reference(&p, "My cat is called Tom.");
    let host = || (Arc::new(plugins.clone()), Sandbox::detect(crate::config::SandboxPref::Bwrap, &p.root, &p.tool_cache(), &[], &[], true), true, true);
    maintenance(&p, &["forget".into(), tom], false, host).unwrap();
    assert_eq!(texts(&export()), ["My dog is called Rex."]);

    // It finds what it has, and that comes up when ezharness's own recall didn't show it.
    let ctl = Controls::new(crate::config::Mode::Auto);
    let (_, recalled, problems) = with_plugins(&h, &memories(&plugins), &ctl, "What is my dog called?", RECALL_WAIT, &never(), String::new);
    assert!(problems.is_empty(), "{problems:?}");
    assert_eq!(recalled[0].notes[0].text, "My dog is called Rex.");
    let (_, recalled, _) = with_plugins(&h, &memories(&plugins), &ctl, "What is my dog called?", RECALL_WAIT, &never(), || store::recall(&p, &ctl, "What is my dog called?").unwrap());
    assert!(recalled.is_empty(), "already there");

    // Forgetting everything: what was said stays forgotten, what's said next is given.
    let said = cli(&h, &plugins, &["notebook".into(), "forget-all".into()]).unwrap();
    assert!(said.starts_with("notebook forgot everything"), "{said}");
    assert!(export().is_empty());
    turn(&p, &mut chat, &[("user", "My bird is called Kiwi.")], true, true);
    sync(&h, &plugins, true, true, &never());
    assert_eq!(texts(&export()), ["My bird is called Kiwi."]);
    // Starting over: all of it again, but not what was forgotten.
    cli(&h, &plugins, &["notebook".into(), "start-over".into()]).unwrap();
    assert!(export().is_empty());
    sync(&h, &plugins, true, true, &never());
    assert_eq!(texts(&export()), ["My dog is called Rex.", "My bird is called Kiwi."]);
    // A page given again, as after ezharness stopped halfway, is kept once.
    let mut book = read_book(&p);
    book.get_mut("notebook").unwrap().cursor = 0;
    book.get_mut("notebook").unwrap().sent.clear();
    write_book(&p, &book).unwrap();
    sync(&h, &plugins, true, true, &never());
    assert_eq!(texts(&export()).len(), 2);
    assert!(cli(&h, &plugins, &["notebook".into(), "nonsense".into()]).unwrap_err().starts_with("usage:"));
    assert!(cli(&h, &plugins, &["other".into(), "export".into()]).unwrap_err().contains("no memory plugin \"other\""));
}

#[test]
fn a_new_archive_means_starting_again() {
    let home = Home::new();
    let old = home.workspace("ws");
    let mut chat = Meta::new("chat");
    turn(&old, &mut chat, &[("user", "Kept in the backup.")], true, true);
    let backup = old.home.join("backup.sqlite3");
    store::maintenance(&old, &["backup".into(), backup.display().to_string()], false).unwrap();
    turn(&old, &mut chat, &[("user", "Not in the backup.")], true, true);
    let Some((plugins, sandbox)) = enabled(&old, "notebook", NOTEBOOK) else { return };
    let h = Host { paths: &old, sandbox: &sandbox, run_commands: true, web: true };
    sync(&h, &plugins, true, true, &never());
    assert_eq!(texts(&cli(&h, &plugins, &["notebook".into(), "export".into()]).unwrap()).len(), 2);
    std::fs::remove_file(store::path(&old)).unwrap();
    store::maintenance(&old, &["restore".into(), backup.display().to_string()], false).unwrap();
    sync(&h, &plugins, true, true, &never());
    assert_eq!(texts(&cli(&h, &plugins, &["notebook".into(), "export".into()]).unwrap()), ["Kept in the backup."]);
}

#[test]
fn a_plugin_that_fails_waits_and_says_why() {
    let home = Home::new();
    let p = home.workspace("ws");
    let mut chat = Meta::new("chat");
    turn(&p, &mut chat, &[("user", "Hello.")], true, true);
    let files = scripted("none");
    let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (*f, t.as_str())).collect();
    let Some((plugins, sandbox)) = enabled(&p, "scripted", &files) else { return };
    let h = Host { paths: &p, sandbox: &sandbox, run_commands: true, web: true };
    data(&p, "scripted", "fail", "no API key\n");
    assert_eq!(sync(&h, &plugins, true, true, &never()), ["memory plugin scripted: exit 3: no API key"]);
    let progress = &read_book(&p)["scripted"];
    assert!(progress.failures == 1 && progress.retry_at > session::now() && progress.cursor == 0, "{}", progress.error);
    // Between turns, not before it's time; when asked, at once.
    let before = requests(&p, "scripted").len();
    assert!(sync(&h, &plugins, false, true, &never()).is_empty());
    assert_eq!(requests(&p, "scripted").len(), before);
    assert!(status(&p, &plugins).contains("last problem: exit 3: no API key; tries again at"), "{}", status(&p, &plugins));
    std::fs::remove_file(p.home.join("plugin-data/scripted/.memory/fail")).unwrap();
    assert_eq!(sync(&h, &plugins, true, true, &never()), ["memory plugin scripted: gave it 1 turn(s)"]);
    let last = requests(&p, "scripted").pop().unwrap();
    assert_eq!((last["version"].clone(), last["op"].clone()), (json!(1), json!("retain")));
    let message = &last["turns"][0]["messages"][0];
    assert_eq!((message["role"].clone(), message["text"].clone()), (json!("user"), json!("Hello.")));
    assert!(message["at"].as_str().unwrap().ends_with('Z') && last["turns"][0]["project"] == "ws", "{last}");

    // Rules that keep it from running.
    let off = Host { paths: &p, sandbox: &sandbox, run_commands: false, web: true };
    assert!(call(&off, memories(&plugins)[0], json!({"op": "export"}), Duration::from_secs(5), &never()).unwrap_err().contains("EZHARNESS_NO_RUN_COMMANDS"));
}

#[test]
fn before_a_message_only_in_the_owners_own_chats() {
    let (rt, ctl, base) = crate::tools::tests::test_rt("memory-plugin");
    let p = rt.paths.clone();
    let mut chat = Meta::new("chat");
    turn(&p, &mut chat, &[("user", "My dog is called Rex.")], true, true);
    let files = scripted("network");
    let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (*f, t.as_str())).collect();
    let Some((plugins, sandbox)) = enabled(&p, "scripted", &files) else { return };
    let dog = reference(&p, "My dog is called Rex.");
    data(&p, "scripted", "answer.json", &json!({"memories": [{"text": "The user's dog is Rex", "references": [dog]}]}).to_string());
    let mut cfg = AiConfig::default();
    (cfg.run_commands, cfg.web) = (true, true);
    let rt = Arc::new(Runtime { sandbox, plugins: crate::plugins::Registry::new(&p.home, &p.root).0, ..rt });
    let (tx, rx) = std::sync::mpsc::channel();
    let t = Turn { cfg: cfg.clone(), plugins: Arc::new(plugins), rt, ctl: ctl.clone(), tx, interactive: false, hooks: Default::default() };
    // Not what was said after the day it asks about.
    assert_eq!(recall(&t, "Which pet did I have as of 2026-01-01?"), "");
    let shown = recall(&t, "Which pet do I have, as of 2099-12-31?");
    assert!(shown.contains(&format!("Notes of the memory plugin scripted, each with the messages it rests on:\n- \"The user's dog is Rex\" [{dog}; ")), "{shown}");
    let asked = requests(&p, "scripted").pop().unwrap();
    assert_eq!((asked["op"].clone(), asked["limit"].clone(), asked["project"].clone()), (json!("recall"), json!(8), json!("ws")));
    let before = asked["before"].as_str().unwrap();
    assert!((before.starts_with("2099-12-31T") || before.starts_with("2100-01-01T")) && asked["today"].as_str().unwrap().len() == 10, "{asked}");
    assert!(rx.try_recv().is_err(), "no problems");
    // Without the web, it can't run, and says so once.
    let t = Turn { cfg: AiConfig { web: false, ..cfg }, ..t };
    recall(&t, "Which pet?");
    recall(&t, "Which pet again?");
    let warned: Vec<String> = rx.try_iter().filter_map(|e| if let Ev::Warn(w) = e { Some(w) } else { None }).collect();
    assert_eq!(warned.len(), 1, "{warned:?}");
    // Another person's chat: only ezharness's own memory, of that chat.
    *lock(&ctl.audience) = "matrix-room".into();
    let before = requests(&p, "scripted").len();
    assert!(!recall(&t, "Which pet do I have?").contains("Notes of the memory plugin"));
    assert_eq!(requests(&p, "scripted").len(), before);
    let _ = std::fs::remove_dir_all(base);
}

#[test]
fn the_memory_plugins_that_come_with_ezharness_run() {
    let home = Home::new();
    let p = home.workspace("ws");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("plugins/mem0");
    let files: Vec<(String, String)> = ["plugin.json", "memory.py"].iter().map(|f| (f.to_string(), std::fs::read_to_string(source.join(f)).unwrap())).collect();
    let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (f.as_str(), t.as_str())).collect();
    let Some((plugins, sandbox)) = enabled(&p, "mem0", &files) else { return };
    if std::env::var_os("EZHARNESS_PLUGIN_MEM0__API_KEY").is_some() {
        return;
    }
    let h = Host { paths: &p, sandbox: &sandbox, run_commands: true, web: true };
    let why = call(&h, memories(&plugins)[0], json!({"op": "export"}), Duration::from_secs(30), &never()).unwrap_err();
    assert_eq!(why, "exit 1: Mem0 isn't set up: put EZHARNESS_PLUGIN_MEM0__API_KEY=… in ~/.ezharness/.env");
    let off = Host { web: false, ..h };
    assert!(call(&off, memories(&plugins)[0], json!({"op": "export"}), Duration::from_secs(30), &never()).unwrap_err().contains("EZHARNESS_WEB=0"));
}

#[test]
fn a_message_forgotten_while_it_is_given_is_forgotten_by_the_plugin() {
    use std::io::Write;
    let home = Home::new();
    let p = home.workspace("ws");
    let mut chat = Meta::new("chat");
    turn(&p, &mut chat, &[("user", "Kept.")], true, true);
    let Some((plugins, sandbox)) = enabled(&p, "notebook", NOTEBOOK) else { return };
    let h = Host { paths: &p, sandbox: &sandbox, run_commands: true, web: true };
    sync(&h, &plugins, true, true, &never());
    turn(&p, &mut chat, &[("user", "Forget this soon.")], true, true);
    // Logged as forgotten, and not saved as forgotten yet: as while it's being forgotten.
    let soon = reference(&p, "Forget this soon.");
    let mut log = std::fs::OpenOptions::new().append(true).create(true).open(share::forgotten_log(&p)).unwrap();
    log.write_all(format!("{}\n", json!({"references": [soon]})).as_bytes()).unwrap();
    assert_eq!(sync(&h, &plugins, true, true, &never()), ["memory plugin notebook: gave it 1 turn(s)"]);
    assert_eq!(texts(&cli(&h, &plugins, &["notebook".into(), "export".into()]).unwrap()), ["Kept."]);
}
