//! A deterministic one-layer Llama, built entirely from synthetic tensors.
//! Zero attention/FFN projections leave a one-hot residual. The output matrix
//! maps each generated piece to the next, then EOS (or repeats for cancellation).
use std::{fs, path::Path};

fn string(bytes: &mut Vec<u8>, text: &str) {
    bytes.extend((text.len() as u64).to_le_bytes());
    bytes.extend(text.as_bytes());
}

pub fn model(path: &Path, pieces: &[&str], repeat: bool) -> std::io::Result<()> {
    const WIDTH: usize = 32;
    let mut vocab = vec!["<unk>".to_owned(), "<s>".to_owned(), "</s>".to_owned()];
    vocab.extend((0..=255).map(|b| format!("<0x{b:02X}>")));
    let first = vocab.len();
    vocab.extend(pieces.iter().map(|p| p.to_string()));
    let mut meta = Vec::new();
    let mut count = 0u64;
    let mut field = |key: &str, kind: u32, value: &[u8]| {
        string(&mut meta, key);
        meta.extend(kind.to_le_bytes());
        meta.extend(value);
        count += 1;
    };
    let mut llama = Vec::new();
    string(&mut llama, "llama");
    field("general.architecture", 8, &llama);
    field("tokenizer.ggml.model", 8, &llama);
    for (key, n) in [
        ("context_length", 2048u32),
        ("embedding_length", WIDTH as u32),
        ("block_count", 1),
        ("feed_forward_length", WIDTH as u32),
        ("attention.head_count", 1),
        ("attention.head_count_kv", 1),
    ] {
        field(&format!("llama.{key}"), 4, &n.to_le_bytes());
    }
    field(
        "llama.attention.layer_norm_rms_epsilon",
        6,
        &1e-5f32.to_le_bytes(),
    );
    let array = |kind: u32| {
        let mut data = kind.to_le_bytes().to_vec();
        data.extend((vocab.len() as u64).to_le_bytes());
        data
    };
    let mut tokens = array(8);
    let mut scores = array(6);
    let mut kinds = array(5);
    for (i, text) in vocab.iter().enumerate() {
        string(&mut tokens, text);
        scores.extend(0f32.to_le_bytes());
        let kind = match i {
            0 => 2u32,
            1 | 2 => 3,
            3..=258 => 6,
            _ => 1,
        };
        kinds.extend(kind.to_le_bytes());
    }
    field("tokenizer.ggml.tokens", 9, &tokens);
    field("tokenizer.ggml.scores", 9, &scores);
    field("tokenizer.ggml.token_type", 9, &kinds);

    let mut tensors = Vec::new();
    let mut data = Vec::new();
    let mut n_tensors = 0u64;
    let mut tensor = |name: &str, rows: usize, values: Vec<f32>| {
        string(&mut tensors, &format!("{name}.weight"));
        tensors.extend(
            if rows == 1 {
                1u32
            } else {
                2
            }
            .to_le_bytes(),
        );
        tensors.extend((WIDTH as u64).to_le_bytes());
        if rows != 1 {
            tensors.extend((rows as u64).to_le_bytes());
        }
        tensors.extend(0u32.to_le_bytes()); // GGML_TYPE_F32
        tensors.extend((data.len() as u64).to_le_bytes());
        data.extend(values.into_iter().flat_map(f32::to_le_bytes));
        n_tensors += 1;
    };
    let mut embedding = vec![0.; WIDTH * vocab.len()];
    let mut output = embedding.clone();
    for i in 0..vocab.len() {
        let column = if i < first {
            0
        } else {
            i - first + 1
        };
        embedding[i * WIDTH + column] = 1.;
    }
    for i in 0..pieces.len() {
        output[(first + i) * WIDTH + i] = 1.;
    }
    output[if repeat {
        first
    } else {
        2
    } * WIDTH
        + pieces.len()] = 1.;
    tensor("token_embd", vocab.len(), embedding);
    // Keep the synthetic sequence deterministic under the service's
    // default nonzero temperature as well as the direct greedy tests.
    for value in &mut output {
        *value *= 32.;
    }
    tensor("output", vocab.len(), output);
    tensor("output_norm", 1, vec![1.; WIDTH]);
    for name in ["attn_norm", "ffn_norm"] {
        tensor(&format!("blk.0.{name}"), 1, vec![1.; WIDTH]);
    }
    for name in [
        "attn_q",
        "attn_k",
        "attn_v",
        "attn_output",
        "ffn_gate",
        "ffn_up",
        "ffn_down",
    ] {
        tensor(&format!("blk.0.{name}"), WIDTH, vec![0.; WIDTH * WIDTH]);
    }
    let mut file = b"GGUF".to_vec();
    file.extend(3u32.to_le_bytes());
    file.extend(n_tensors.to_le_bytes());
    file.extend(count.to_le_bytes());
    file.extend(meta);
    file.extend(tensors);
    file.resize(file.len().next_multiple_of(32), 0);
    file.extend(data);
    fs::write(path, file)
}
