"""Private stdio worker. Called by ezharness with a local asset directory."""
import hashlib
import json
import os
from pathlib import Path
import sys

root = Path(sys.argv[1]).resolve()
models = {}
VERSIONS = {}
THREADS = min(4, os.cpu_count() or 4)
if sys.argv[2:] == ["background"]:
    os.nice(10)


def load(key):
    if key in models:
        return models[key]
    manifest = json.loads((root / "manifest.json").read_text())
    section = manifest[key]
    files = {}
    for name, entry in section["files"].items():
        path = (root / entry["path"]).resolve()
        if not path.is_relative_to(root):
            raise ValueError("model asset outside asset directory")
        with path.open("rb") as stream:
            actual = hashlib.file_digest(stream, "sha256").hexdigest()
        if actual != entry["sha256"]:
            raise ValueError(f"invalid digest for {key} {name}")
        files[name] = path
    VERSIONS[key] = hashlib.sha256(json.dumps(section, sort_keys=True).encode()).hexdigest()
    if key == "extract":
        # Rather learn nothing than push the machine into swapping.
        need = files["model"].stat().st_size * 3 // 2
        info = Path("/proc/meminfo").read_text().splitlines()
        free = next(int(v.split()[1]) * 1024 for v in info if v.startswith("MemAvailable"))
        if free < need:
            raise ValueError(f"not enough free memory to learn: {need >> 20} MB needed, {free >> 20} MB free")
        from llama_cpp import Llama
        model = Llama(model_path=str(files["model"]), n_ctx=8192, n_threads=THREADS, verbose=False)
    else:
        import onnxruntime as ort
        from tokenizers import Tokenizer
        tokenizer = Tokenizer.from_file(str(files["tokenizer"]))
        tokenizer.enable_truncation(max_length=512)
        tokenizer.enable_padding()
        settings = ort.SessionOptions()
        settings.intra_op_num_threads = THREADS
        model = (tokenizer, ort.InferenceSession(str(files["model"]), sess_options=settings,
                                                 providers=["CPUExecutionProvider"]))
    models[key] = model
    return model


def predict(key, texts):
    import numpy as np
    tokenizer, runner = load(key)
    tokens = tokenizer.encode_batch(texts)
    values = {name: np.array([getattr(t, attr) for t in tokens], dtype=np.int64)
              for name, attr in [("input_ids", "ids"), ("attention_mask", "attention_mask"),
                                 ("token_type_ids", "type_ids")]}
    out = runner.run(None, {item.name: values[item.name] for item in runner.get_inputs()})[0]
    if key == "embed":
        return (out[:, 0, :] if out.ndim == 3 else out).tolist()
    return out.reshape(-1).tolist()


def object_schema(properties):
    return {"type": "object", "properties": properties, "required": list(properties),
            "additionalProperties": False}


CLAIM_SCHEMA = object_schema({
    "source": {"type": "integer"},
    "kind": {"enum": ["decision", "preference", "fact"]},
    "subject": {"type": "string"},
    "assertion": {"type": "string"},
    "quote": {"type": "string"},
    "replaces": {"type": "integer"},
})
ANSWER_SCHEMA = object_schema({
    "text": {"type": "string"},
    "citations": {"type": "array", "items": {"type": "string"}},
    "abstain": {"type": "boolean"},
})

def handle(request):
    op = request["op"]
    if op == "embed":
        prefix = "Represent this sentence for searching relevant passages: " if request["query"] else ""
        return {"vectors": predict(op, [prefix + t for t in request["texts"]])}
    if op == "rerank":
        return {"scores": predict(op, [(request["query"], t) for t in request["texts"]])}
    if op == "extract":
        model = load(op)
        result = model.create_chat_completion(
            messages=[
                {"role": "system", "content": request["system"]},
                {"role": "user", "content": json.dumps(request["events"], ensure_ascii=False)},
            ], temperature=0, max_tokens=1024, response_format={"type": "json_object", "schema": object_schema({"claims": {"type": "array", "items": CLAIM_SCHEMA}})},
        )
        return json.loads(result["choices"][0]["message"]["content"])
    if op == "answer":
        model = load("extract")
        result = model.create_chat_completion(
            messages=[
                {"role": "system", "content": (
                    "Answer a memory question from the quoted evidence only. "
                    "Return JSON with text, a list of citation strings from the evidence, "
                    "and abstain (boolean). If evidence cannot answer, abstain. "
                    "Distinguish verified facts from proposals and disputed reports."
                )},
                {"role": "user", "content": json.dumps({"query": request["query"], "evidence": request["evidence"]})},
            ], temperature=0, max_tokens=350, response_format={"type": "json_object", "schema": ANSWER_SCHEMA},
        )
        VERSIONS[op] = VERSIONS["extract"]
        return {"answer": json.loads(result["choices"][0]["message"]["content"])}
    raise ValueError("unknown local memory operation")


for line in sys.stdin:
    try:
        request = json.loads(line)
        reply = handle(request)
        print(json.dumps({"protocol": 1, "version": VERSIONS[request["op"]], **reply}, allow_nan=False), flush=True)
    except Exception as error:
        print(json.dumps({"protocol": 1, "error": str(error)[:500]}), flush=True)
