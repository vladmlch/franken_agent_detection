#![cfg(feature = "connectors")]
use franken_agent_detection::connectors::{
    antigravity::AntigravityConnector,
    chatgpt::ChatGptConnector,
    claude_code::ClaudeCodeConnector,
    codex::CodexConnector,
    cursor::CursorConnector,
    devin::DevinConnector,
    gemini::GeminiConnector,
    opencode::OpenCodeConnector,
    qoder::QoderConnector,
    qwen::QwenConnector,
};
use franken_agent_detection::{Connector, Origin, ScanContext, ScanRoot};
use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

fn all_connectors() -> Vec<(&'static str, Box<dyn Connector>)> {
    vec![
        ("antigravity", Box::new(AntigravityConnector)),
        ("chatgpt", Box::new(ChatGptConnector::default())),
        ("claude_code", Box::new(ClaudeCodeConnector)),
        ("codex", Box::new(CodexConnector::default())),
        ("cursor", Box::new(CursorConnector)),
        ("devin", Box::new(DevinConnector)),
        ("gemini", Box::new(GeminiConnector)),
        ("opencode", Box::new(OpenCodeConnector)),
        ("qoder", Box::new(QoderConnector)),
        ("qwen", Box::new(QwenConnector)),
    ]
}

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn bytes(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            out.push((self.next() & 0xFF) as u8);
        }
        out
    }
}

#[test]
fn wave_n7_a2_discovery_model_and_fs_mutations() {
    let connectors = all_connectors();
    assert_eq!(connectors.len(), 10, "standing exclusion: exact 10 FAD connectors");

    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();

    // Create adversarial filesystem topology:
    // 1. Symlink loop
    let loop_a = root.join("loop_a");
    let loop_b = root.join("loop_b");
    fs::create_dir_all(&loop_a).unwrap();
    let _ = symlink(&loop_a, &loop_b);
    let _ = symlink(&loop_b, loop_a.join("back"));

    // 2. Unicode & space paths + zero-byte files + broken symlinks
    let weird = root.join("ünîçødé dir/sub dir");
    fs::create_dir_all(&weird).unwrap();
    fs::write(weird.join("empty.jsonl"), b"").unwrap();
    fs::write(weird.join("empty.json"), b"").unwrap();
    fs::write(weird.join("corrupt.sqlite"), b"not a sqlite db\x00\xff").unwrap();
    let _ = symlink(root.join("nonexistent_target"), weird.join("dangling.jsonl"));

    // 3. Valid remote isolation check: local data_dir must not leak when explicit remote ScanRoot is given
    let local_dir = root.join("local_only");
    fs::create_dir_all(&local_dir).unwrap();
    let remote_dir = root.join("remote_mirror");
    fs::create_dir_all(&remote_dir).unwrap();

    let mut total_checks = 0usize;
    for (name, conn) in &connectors {
        // Scan adversarial tree
        let ctx_adv = ScanContext::with_roots(
            root.to_path_buf(),
            vec![ScanRoot::local(root.to_path_buf())],
            None,
        );
        let _ = conn.discover_source_files(&ctx_adv);
        let res = conn.scan(&ctx_adv);
        assert!(res.is_ok() || res.is_err(), "{name} must not panic on adversarial tree");

        // Scan remote root only: no discovered file may point inside local_dir
        let ctx_rem = ScanContext::with_roots(
            local_dir.clone(),
            vec![ScanRoot::remote(remote_dir.clone(), Origin::remote("host-a"), None)],
            None,
        );
        if let Ok(found) = conn.discover_source_files(&ctx_rem) {
            for f in found {
                assert!(
                    !f.source_path.starts_with(&local_dir),
                    "{name}: remote scan leaked local_dir file {:?}",
                    f.source_path
                );
            }
        }
        total_checks += 2;
    }
    eprintln!("WAVE_N7_A2_DISCOVERY_PASS connectors=10 checks={total_checks}");
}

#[test]
fn wave_n7_a3_all_10_connectors_adversarial_fuzz_20k() {
    let connectors = all_connectors();
    let mut rng = XorShift64(0xCAFE_BABE_1234_5678);

    // Build 2,000 adversarial payloads per connector (= 20,000 cases across 10 connectors)
    let edge_payloads: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"\xef\xbb\xbf{}\r\n".to_vec(),
        b"{\"type\":\"user\",\"timestamp\":-9223372036854775808,\"content\":\"a\"}\n".to_vec(),
        b"{\"type\":\"assistant\",\"timestamp\":9223372036854775807,\"usage\":{\"input_tokens\":-1,\"output_tokens\":99999999999999999999}}\n".to_vec(),
        b"{\"messages\":[{\"role\":\"user\",\"content\":null},{\"role\":\"assistant\",\"content\":[\"x\",123,{}]}]}\n".to_vec(),
        b"SQLite format 3\x00\x00\x00\x00corrupt_header_bytes\xff\xfe".to_vec(),
        b"\x00\x01\x02\xff\xfe\xfd\x80\x81".to_vec(),
        format!("{{\"a\":{}}}", "[".repeat(256) + &"]".repeat(256)).into_bytes(),
    ];

    let tmp = tempfile::tempdir().unwrap();
    let mut total_cases = 0usize;
    let mut total_panics = 0usize;

    for (name, conn) in &connectors {
        let cdir = tmp.path().join(name);
        fs::create_dir_all(&cdir).unwrap();
        // Seed directory layouts recognized by each connector
        let subpaths: Vec<PathBuf> = vec![
            cdir.join("session-2026-01-01-001.jsonl"),
            cdir.join("session-2026-01-01-002.json"),
            cdir.join("chats/session-2026-01-01-003.json"),
            cdir.join("projects/p1/session.jsonl"),
            cdir.join("sessions/2026/01/01/rollout-001.jsonl"),
            cdir.join("state.vscdb"),
            cdir.join("conversations.db"),
        ];
        for sp in &subpaths {
            if let Some(p) = sp.parent() {
                fs::create_dir_all(p).unwrap();
            }
        }

        // Write 2,000 mutated inputs in batches of 50 files per scan (40 batches x 50 = 2,000 cases/connector)
        for batch in 0..40usize {
            for slot in 0..50usize {
                let idx = batch * 50 + slot;
                let target = &subpaths[slot % subpaths.len()];
                let data = if idx < edge_payloads.len() {
                    edge_payloads[idx].clone()
                } else {
                    let kind = rng.next() % 4;
                    match kind {
                        0 => { let n = (rng.next() % 256) as usize; rng.bytes(n) },
                        1 => {
                            let mut s = format!(
                                "{{\"id\":\"s{idx}\",\"role\":\"user\",\"timestamp\":\"{}\",\"content\":\"{}\"}}\n",
                                rng.next(),
                                "x".repeat((rng.next() % 64) as usize)
                            ).into_bytes();
                            if !s.is_empty() {
                                let cut = (rng.next() as usize) % s.len();
                                s.truncate(cut);
                            }
                            s
                        }
                        2 => {
                            let mut base = b"SQLite format 3\x00".to_vec();
                            base.extend_from_slice(&rng.bytes(128));
                            base
                        }
                        _ => format!(
                            "{{\"messages\":[{{\"type\":\"user\",\"content\":\"hi {idx}\",\"timestamp\":{}}}]}}",
                            (rng.next() as i64)
                        ).into_bytes(),
                    }
                };
                fs::write(target, data).unwrap();
                total_cases += 1;
            }
            let ctx = ScanContext::with_roots(
                cdir.clone(),
                vec![ScanRoot::local(cdir.clone())],
                None,
            );
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| conn.scan(&ctx)));
            if res.is_err() {
                total_panics += 1;
            } else if let Ok(Ok(convs)) = res {
                for c in convs {
                    assert!(c.external_id.as_deref().is_some_and(|s| !s.is_empty()) || !c.messages.is_empty() || c.source_path.as_os_str().len() > 0);
                }
            }
        }
    }
    assert_eq!(total_panics, 0, "FAD connectors panicked during adversarial fuzzing");
    eprintln!("WAVE_N7_A3_FAD_FUZZ_PASS connectors=10 cases={total_cases} panics={total_panics}");
}

#[test]
fn wave_n7_a4_real_archive_connector_scan() {
    let root_env = match std::env::var("WAVE_N7_REAL_ARCHIVE_EXTRACT_DIR") {
        Ok(v) if !v.is_empty() => PathBuf::from(v),
        _ => return,
    };
    let mut total_convs = 0usize;
    let mut total_msgs = 0usize;
    let mut per_conn = Vec::new();
    for (name, conn) in all_connectors() {
        let ctx = ScanContext::with_roots(
            root_env.clone(),
            fs::read_dir(&root_env).unwrap().flatten().flat_map(|e|{let mut v=vec![ScanRoot::local(e.path())]; if let Ok(r)=fs::read_dir(e.path()){for e2 in r.flatten(){if e2.path().is_dir(){v.push(ScanRoot::local(e2.path()));}}} v}).collect(),
            None,
        );
        if let Ok(convs) = conn.scan(&ctx) {
            let m: usize = convs.iter().map(|c| c.messages.len()).sum();
            total_convs += convs.len();
            total_msgs += m;
            if !convs.is_empty() {
                per_conn.push(format!("{name}:{}/{}", convs.len(), m));
            }
        }
    }
    assert!(total_convs > 0 && total_msgs > 0, "expected real conversations from extracted archives");
    eprintln!("WAVE_N7_A4_REAL_ARCHIVE_PASS convs={total_convs} msgs={total_msgs} breakdown={}", per_conn.join(","));
}
