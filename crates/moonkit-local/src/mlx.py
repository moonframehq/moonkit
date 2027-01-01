"""Persistent private MLX-LM worker. Only JSON frames go to the parent."""

import inspect
import json
from pathlib import Path
import sys

wire = sys.stdout
sys.stdout = sys.stderr

import mlx_lm
from mlx.utils import tree_flatten
from mlx_lm.sample_utils import make_sampler


def emit(kind, **fields):
    print(json.dumps({"type": kind, **fields}), file=wire, flush=True)


def load():
    settings = json.loads(input())
    root = Path(settings["path"]).resolve(strict=True)
    config = json.loads((root / "config.json").read_text(encoding="utf-8"))
    if "model_file" in config or not list(root.glob("*.safetensors")):
        raise ValueError("expected local model data with built-in architecture")
    model, tokenizer = mlx_lm.load(
        str(root),
        tokenizer_config={"trust_remote_code": False},
        trust_remote_code=False,
    )
    size = sum(p.nbytes for _, p in tree_flatten(model.parameters()))
    context = settings["context"]
    # Multimodal configs can carry the language model's limit under
    # text_config. Keep the smaller valid limit across model and tokenizer.
    for source in (config, config.get("text_config")):
        if not isinstance(source, dict):
            continue
        for key in ("max_position_embeddings", "n_positions", "max_seq_len"):
            limit = source.get(key)
            if type(limit) is int and limit > 0:
                context = min(limit, context)
    limit = getattr(tokenizer, "model_max_length", None)
    if type(limit) is int and limit > 0:
        context = min(limit, context)
    emit("ready", bytes=size, context=context)
    return model, tokenizer, context


def generate(request, model, tokenizer, context):
    prompt = request["prompt"]
    bos = tokenizer.bos_token
    tokens = tokenizer.encode(prompt, add_special_tokens=not bos or not prompt.startswith(bos))
    remaining = context - len(tokens)
    if remaining <= 0:
        emit("overflow")
        return
    maximum = min(remaining, request["max_tokens"])
    sampler = make_sampler(temp=request["temperature"])
    stream = mlx_lm.stream_generate(
        model, tokenizer, prompt=tokens, max_tokens=maximum, sampler=sampler
    )
    try:
        for chunk in stream:
            if chunk.text:
                emit("delta", text=chunk.text)
                # Let the parent detect split template delimiters and stop
                # immediately, without generating an entire second turn.
                if input() == "stop":
                    break
            if chunk.finish_reason == "length":
                emit("interrupted" if maximum == remaining else "limit")
                return
            if chunk.finish_reason == "stop":
                break
        else:
            raise RuntimeError("generation stopped without a terminal reason")
        emit("done", input_tokens=chunk.prompt_tokens, output_tokens=chunk.generation_tokens)
    finally:
        stream.close()


if sys.argv[1:] == ["--probe"]:
    # Never rely on a catch-all **kwargs to honor the no-remote-code flag.
    loader = inspect.signature(mlx_lm.load)
    if "trust_remote_code" not in loader.parameters:
        sys.exit(1)
    loader.bind("model", tokenizer_config={}, trust_remote_code=False)
    inspect.signature(make_sampler).bind(temp=0.0)
    inspect.signature(mlx_lm.stream_generate).bind(
        None, None, prompt=[], max_tokens=1, sampler=None
    )
    sys.exit(0)


loaded = load()
for line in sys.stdin:
    generate(json.loads(line), *loaded)
