//! Embedding and reranking in-process. ONNX Runtime is loaded at run time from
//! the model folder, so ezharness builds and runs without it, and the Python
//! worker is needed only for the learning model, or when the library isn't
//! there. The answers match `worker.py`'s: the same models, tokenizer settings
//! and version names, so vectors already stored stay valid.

use crate::native_memory::Result;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use tokenizers::{EncodeInput, PaddingParams, Tokenizer, TruncationParams};

/// Where setup puts the library, by platform.
pub(super) const LIBRARY: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else if cfg!(target_os = "macos") {
    "libonnxruntime.dylib"
} else {
    "libonnxruntime.so"
};

/// A process can load the library once.
static RUNTIME: OnceLock<std::result::Result<ort::environment::Environment, String>> = OnceLock::new();

/// Can this run here, without Python?
pub(super) fn available(models: &Path) -> bool {
    models.join(LIBRARY).is_file()
}

fn manifest(models: &Path) -> Result<Value> {
    let text = std::fs::read_to_string(models.join("manifest.json")).map_err(|e| format!("memory manifest: {e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("memory manifest: {e}"))
}

fn digest(path: &Path) -> Result<String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let (mut hash, mut buffer) = (Sha256::new(), vec![0u8; 1 << 20]);
    loop {
        match file.read(&mut buffer).map_err(|e| format!("{}: {e}", path.display()))? {
            0 => break,
            n => hash.update(&buffer[..n]),
        }
    }
    Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// A file the manifest names, checked against its digest, as `worker.py` does.
fn checked(models: &Path, section: &Value, name: &str) -> Result<PathBuf> {
    let entry = &section["files"][name];
    let file = entry["path"].as_str().ok_or_else(|| format!("memory manifest: no {name}"))?;
    let path = models.join(file);
    if Path::new(file).components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return Err("model asset outside asset directory".into());
    }
    if Some(digest(&path)?.as_str()) != entry["sha256"].as_str() {
        return Err(format!("invalid digest for {name} {file}"));
    }
    Ok(path)
}

/// JSON as Python's `json.dumps(value, sort_keys=True)` writes it: the version
/// name is its SHA-256, and must not change with the language.
fn python_json(value: &Value, out: &mut String) {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                python_string(key, out);
                out.push_str(": ");
                python_json(&map[key], out);
            }
            out.push('}');
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                python_json(item, out);
            }
            out.push(']');
        }
        Value::String(s) => python_string(s, out),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Null => out.push_str("null"),
        Value::Number(n) => out.push_str(&n.to_string()),
    }
}

fn python_string(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut units = [0u16; 2];
                for unit in c.encode_utf16(&mut units) {
                    out.push_str(&format!("\\u{unit:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub(super) fn version(section: &Value) -> String {
    let mut text = String::new();
    python_json(section, &mut text);
    Sha256::digest(text.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

struct Model {
    tokenizer: Tokenizer,
    session: ort::session::Session,
    version: String,
}

/// The embedding and reranking models, loaded when first asked for.
#[derive(Default)]
pub(super) struct Models {
    embed: Option<Model>,
    rerank: Option<Model>,
}

/// Does ONNX Runtime load here? ort panics on a library it can't use (one
/// older than the API it needs), so a panic is caught and said too.
pub(super) fn loads(models: &Path) -> Result<()> {
    match std::panic::catch_unwind(|| runtime(models).map(|_| ())) {
        Ok(result) => result,
        Err(panic) => Err(format!(
            "ONNX Runtime: {}",
            panic.downcast_ref::<&str>().copied().or(panic.downcast_ref::<String>().map(String::as_str)).unwrap_or("it failed to load")
        )),
    }
}

fn runtime(models: &Path) -> Result<&'static ort::environment::Environment> {
    let library = models.join(LIBRARY);
    RUNTIME
        .get_or_init(|| {
            let section = manifest(models)?;
            checked(models, &section["runtime"], "library")?;
            ort::init_from(&library)
                .map_err(|e| format!("ONNX Runtime: {e}"))?
                .with_name("ezharness-memory")
                .build()
                .map_err(|e| format!("ONNX Runtime: {e}"))
        })
        .as_ref()
        .map_err(Clone::clone)
}

fn load(models: &Path, key: &str) -> Result<Model> {
    let environment = runtime(models)?;
    let section = manifest(models)?[key].clone();
    let model = checked(models, &section, "model")?;
    let mut tokenizer = Tokenizer::from_file(checked(models, &section, "tokenizer")?).map_err(|e| format!("{key} tokenizer: {e}"))?;
    tokenizer
        .with_truncation(Some(TruncationParams { max_length: 512, ..Default::default() }))
        .map_err(|e| format!("{key} tokenizer: {e}"))?
        .with_padding(Some(PaddingParams::default()));
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(4);
    let session = ort::session::Session::builder(environment)
        .map_err(|e| format!("{key} model: {e}"))?
        .with_intra_threads(threads)
        .map_err(|e| format!("{key} model: {e}"))?
        .commit_from_file(model)
        .map_err(|e| format!("{key} model: {e}"))?;
    Ok(Model { tokenizer, session, version: version(&section) })
}

impl Models {
    /// Answers `embed` and `rerank` as `worker.py` does.
    pub(super) fn handle(&mut self, models: &Path, request: &Value) -> Result<Value> {
        match request["op"].as_str() {
            Some("embed") => {
                let prefix = if request["query"].as_bool() == Some(true) { "Represent this sentence for searching relevant passages: " } else { "" };
                let texts: Vec<EncodeInput> = strings(&request["texts"])?.into_iter().map(|t| format!("{prefix}{t}").into()).collect();
                let model = model(&mut self.embed, models, "embed")?;
                let (shape, out) = predict(model, texts)?;
                let rows = shape.first().copied().unwrap_or(0);
                let width = *shape.last().unwrap_or(&0);
                // The first token's vector (CLS), from [rows, tokens, width] or [rows, width].
                let stride = if shape.len() == 3 { shape[1] * width } else { width };
                let vectors: Vec<&[f32]> = (0..rows).map(|r| &out[r * stride..r * stride + width]).collect();
                Ok(json!({"protocol": 1, "version": model.version, "vectors": vectors}))
            }
            Some("rerank") => {
                let query = request["query"].as_str().ok_or("rerank: no query")?;
                let texts: Vec<EncodeInput> = strings(&request["texts"])?.into_iter().map(|t| (query.to_string(), t).into()).collect();
                let model = model(&mut self.rerank, models, "rerank")?;
                let (_, scores) = predict(model, texts)?;
                Ok(json!({"protocol": 1, "version": model.version, "scores": scores}))
            }
            _ => Err("unknown local memory operation".into()),
        }
    }
}

fn model<'a>(slot: &'a mut Option<Model>, models: &Path, key: &str) -> Result<&'a mut Model> {
    if slot.is_none() {
        *slot = Some(load(models, key)?);
    }
    slot.as_mut().ok_or_else(|| "memory model unavailable".into())
}

fn strings(value: &Value) -> Result<Vec<String>> {
    serde_json::from_value(value.clone()).map_err(|e| format!("memory request: {e}"))
}

fn predict(model: &mut Model, texts: Vec<EncodeInput>) -> Result<(Vec<usize>, Vec<f32>)> {
    if texts.is_empty() {
        return Ok((vec![0], vec![]));
    }
    let tokens = model.tokenizer.encode_batch(texts, true).map_err(|e| format!("tokenizer: {e}"))?;
    let (rows, width) = (tokens.len(), tokens[0].get_ids().len());
    let column = |pick: fn(&tokenizers::Encoding) -> &[u32]| -> Vec<i64> { tokens.iter().flat_map(|t| pick(t).iter().map(|&v| i64::from(v))).collect() };
    let mut inputs: Vec<(String, ort::session::SessionInputValue)> = Vec::new();
    for input in model.session.inputs() {
        let values = match input.name() {
            "input_ids" => column(|t| t.get_ids()),
            "attention_mask" => column(|t| t.get_attention_mask()),
            "token_type_ids" => column(|t| t.get_type_ids()),
            other => return Err(format!("model input {other} is not known")),
        };
        let tensor = ort::value::Tensor::from_array(([rows, width], values)).map_err(|e| format!("model input: {e}"))?;
        inputs.push((input.name().to_string(), tensor.into()));
    }
    let outputs = model.session.run(inputs).map_err(|e| format!("model: {e}"))?;
    let (shape, data) = outputs[0].try_extract_tensor::<f32>().map_err(|e| format!("model output: {e}"))?;
    Ok((shape.iter().map(|&d| d.max(0) as usize).collect(), data.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_named_as_python_names_it() {
        // hashlib.sha256(json.dumps(section, sort_keys=True).encode()).hexdigest()
        let section = json!({"repo": "a/b", "files": {"model": {"sha256": "00", "path": "m.onnx"}}, "note": "café \"x\"\n"});
        let mut text = String::new();
        python_json(&section, &mut text);
        assert_eq!(text, r#"{"files": {"model": {"path": "m.onnx", "sha256": "00"}}, "note": "caf\u00e9 \"x\"\n", "repo": "a/b"}"#);
    }

    /// With the search models and the library installed, both paths give the
    /// same numbers. `EZHARNESS_TEST_MODELS=~/.ezharness/memory-models`.
    #[test]
    #[ignore = "needs the search models, the ONNX Runtime library and Python's onnxruntime"]
    fn it_answers_as_the_python_worker_does() {
        let models = PathBuf::from(std::env::var("EZHARNESS_TEST_MODELS").expect("EZHARNESS_TEST_MODELS"));
        let python = models.join("venv/bin/python");
        let requests = [
            json!({"op": "embed", "query": false, "texts": ["We moved the build to Bun last week.", "Pin the Node version in CI.", "ünïcode — and a much longer sentence that runs on for a while to make the padding matter"]}),
            json!({"op": "embed", "query": true, "texts": ["which runtime builds the project?"]}),
            json!({"op": "rerank", "query": "which runtime builds the project?", "texts": ["We moved the build to Bun last week.", "Lunch was good."]}),
        ];
        let mut child = std::process::Command::new(python)
            .args(["-I", "-u", "-c", include_str!("worker.py")])
            .arg(&models)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        for r in &requests {
            use std::io::Write;
            writeln!(input, "{r}").unwrap();
        }
        drop(input);
        let out = child.wait_with_output().unwrap();
        let mut native = Models::default();
        for (r, line) in requests.iter().zip(String::from_utf8(out.stdout).unwrap().lines()) {
            let python: Value = serde_json::from_str(line).unwrap();
            let rust = native.handle(&models, r).unwrap();
            assert_eq!(rust["version"], python["version"], "{r}");
            let key = if r["op"] == "embed" { "vectors" } else { "scores" };
            let flat = |v: &Value| -> Vec<f64> {
                let mut all = vec![];
                let mut stack = vec![v.clone()];
                while let Some(x) = stack.pop() {
                    match x {
                        Value::Array(a) => stack.extend(a.into_iter().rev()),
                        n => all.push(n.as_f64().unwrap()),
                    }
                }
                all
            };
            let (a, b) = (flat(&rust[key]), flat(&python[key]));
            assert_eq!(a.len(), b.len(), "{r}");
            let l2 = a.iter().zip(&b).map(|(x, y)| (x - y).powi(2)).sum::<f64>().sqrt();
            eprintln!("{} L2 distance {l2:e}", r["op"]);
            assert!(l2 <= 1e-5, "{r}: L2 distance {l2}");
        }
    }
}
