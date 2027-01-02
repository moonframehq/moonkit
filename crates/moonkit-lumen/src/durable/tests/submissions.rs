use {
    crate::durable::{
        Attachment, Body, Content, ContentHasher, Destination, Fingerprint, Payload, Session,
        SessionScope, Submission, SubmissionId, SubmissionKind, VerifiedReader,
    },
    std::{io::Read, path::PathBuf},
};

fn attachment(name: &str, media_type: &str, bytes: &[u8]) -> Attachment {
    Attachment {
        name: name.into(),
        media_type: media_type.into(),
        content: Content::read(bytes).unwrap(),
    }
}

fn body() -> Body {
    Body {
        kind: SubmissionKind::Prompt,
        destination: Destination("provider/account".into()),
        input: Payload::new(1, "fix it"),
        attachments: vec![attachment("a.txt", "text/plain", b"one")],
    }
}

fn freeze(body: Body) -> Submission {
    Submission::freeze(
        "submission".parse().unwrap(),
        "chat".parse().unwrap(),
        Session::created().generation.reset(),
        body,
    )
}

#[test]
fn every_part_of_the_body_changes_the_fingerprint() {
    type Change = fn(&mut Body);
    let changes: &[Change] = &[
        |b| b.kind = SubmissionKind::Command,
        |b| b.destination.0.push('2'),
        |b| b.input.version = 2,
        |b| b.input.bytes.push(b' '),
        |b| b.attachments.clear(),
        |b| b.attachments.push(attachment("b", "text/plain", b"")),
        |b| b.attachments[0].name.push('x'),
        |b| b.attachments[0].media_type.push('x'),
        // Same name and length, as when a file is replaced in place.
        |b| b.attachments[0].content = Content::read(&b"two"[..]).unwrap(),
        // The same bytes split differently between two fields.
        |b| {
            b.attachments[0].name = "a.txtt".into();
            b.attachments[0].media_type = "ext/plain".into();
        },
        |b| {
            b.destination.0 = "provider/accoun".into();
            b.input.bytes.insert(0, b't');
        },
    ];
    let original = freeze(body()).fingerprint();
    for (index, change) in changes.iter().enumerate() {
        let mut changed = body();
        change(&mut changed);
        assert_ne!(freeze(changed).fingerprint(), original, "change {index}");
    }
    assert_eq!(freeze(body()).fingerprint(), original);
}

#[test]
fn a_large_attachment_hashes_the_same_in_any_chunks() {
    const LEN: u64 = 5 * 1024 * 1024 + 7;
    let whole = Content::read(std::io::repeat(7).take(LEN)).unwrap();
    let mut hasher = ContentHasher::default();
    let chunk = [7; 1_000];
    let mut left = LEN as usize;
    while left > 0 {
        let count = left.min(chunk.len());
        hasher.update(&chunk[..count]);
        left -= count;
    }
    assert_eq!(hasher.finish(), whole);
    assert_eq!(whole.len(), LEN);
}

#[test]
fn damaged_content_fails_instead_of_ending() {
    let content = Content::of(b"whole");
    let read = |bytes: &'static [u8]| {
        let mut found = Vec::new();
        VerifiedReader::new(bytes, content)
            .read_to_end(&mut found)
            .map(|_| found)
    };
    assert_eq!(read(b"whole").unwrap(), b"whole");
    for damaged in [&b"who"[..], b"", b"whale", b"whole more"] {
        let error = read(damaged).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }
}

#[test]
fn an_altered_submission_cannot_be_read_back() {
    let submission = freeze(body());
    let saved = serde_json::to_value(&submission).unwrap();
    let read = serde_json::from_value::<Submission>(saved.clone()).unwrap();
    assert_eq!(read, submission);
    let mut altered = saved;
    altered["body"]["destination"] = "elsewhere".into();
    assert!(serde_json::from_value::<Submission>(altered).is_err());
}

#[test]
fn fingerprints_parse_only_in_their_one_spelling() {
    let text = freeze(body()).fingerprint().to_string();
    assert_eq!(text.parse::<Fingerprint>().unwrap().to_string(), text);
    let digest = text.strip_prefix("v1:").unwrap();
    let upper = format!("v1:{}", "A".repeat(64));
    for wrong in [digest, &text[..66], &upper, &format!("v2:{digest}")] {
        assert!(wrong.parse::<Fingerprint>().is_err(), "{wrong}");
    }
}

#[test]
fn ids_and_scopes_refuse_what_cannot_be_one() {
    for wrong in ["", "a\nb", &"x".repeat(129)] {
        assert!(wrong.parse::<SubmissionId>().is_err());
        let json = serde_json::Value::from(wrong);
        assert!(serde_json::from_value::<SubmissionId>(json).is_err());
    }
    let root = std::env::temp_dir().canonicalize().unwrap();
    let scope = |path| SessionScope::new("lumen", path, "s".parse().unwrap());
    assert!(scope(root.clone()).is_ok());
    // Joining a canonical Windows path would resolve these, so add them as text.
    let ending = |name: &str| {
        let mut path = root.clone().into_os_string();
        path.push(std::path::MAIN_SEPARATOR_STR);
        path.push(name);
        PathBuf::from(path)
    };
    for wrong in [ending("."), ending(".."), "relative".into()] {
        assert!(scope(wrong.clone()).is_err(), "{}", wrong.display());
    }
    assert!(SessionScope::new("", root, "s".parse().unwrap()).is_err());
}

#[test]
fn debug_output_leaves_out_what_was_said() {
    let text = format!("{:?}", freeze(body()));
    assert!(!text.contains("fix it") && !text.contains("102, 105"));
    assert!(text.contains("Payload(v1, 6 bytes)"));
}
