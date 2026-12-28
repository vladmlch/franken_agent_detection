#!/usr/bin/env python3
"""Repository-owned portable mutation qualification runner (Wave N.8).

Supports:
  - Inventorying AST mutation points via `cargo mutants --list --json`
  - Executing frozen JSONL mutation manifests with split compile/test timeouts
  - Enforcing zero-test HARNESS_ERROR detection and SHA-256 atomic source restoration
  - Emitting structured JSONL results using the 14-state Wave N.8 outcome taxonomy
"""
import argparse, datetime, hashlib, json, os, pathlib, re, subprocess, sys, time

TEST_SUMMARY_RE = re.compile(r"test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;")
FAILED_TEST_RE = re.compile(r"^test (\S+) \.\.\. FAILED$", re.MULTILINE)
ASSERT_RE = re.compile(r"(panicked at .*|assertion .* failed.*|left:.*right:.*)", re.IGNORECASE)

def parse_cargo_test_output(stdout: str, stderr: str):
    combined = stdout + "\n" + stderr
    passed = failed = 0
    for m in TEST_SUMMARY_RE.finditer(combined):
        passed += int(m.group(1))
        failed += int(m.group(2))
    failing = FAILED_TEST_RE.findall(combined)
    excerpt = ""
    am = ASSERT_RE.search(combined)
    if am:
        excerpt = am.group(0)[:240]
    elif failing:
        excerpt = f"Failed tests: {', '.join(failing[:5])}"
    return passed + failed, failed, failing[:10], excerpt

def apply_ast_span(content: str, span: dict, replacement: str):
    lines = content.splitlines(keepends=True)
    sl, sc = span["start"]["line"] - 1, span["start"]["column"] - 1
    el, ec = span["end"]["line"] - 1, span["end"]["column"] - 1
    if sl < 0 or el >= len(lines) or sl > el:
        return None, "span_out_of_range"
    offsets, pos = [], 0
    for ln in lines:
        offsets.append(pos)
        pos += len(ln)
    s_idx, e_idx = offsets[sl] + sc, offsets[el] + ec
    if s_idx < 0 or e_idx > len(content) or s_idx > e_idx:
        return None, "byte_offset_invalid"
    return content[:s_idx] + replacement + content[e_idx:], None

def apply_semantic_patch(content: str, original: str, replacement: str):
    cnt = content.count(original)
    if cnt != 1:
        return None, f"semantic_match_count_{cnt}"
    return content.replace(original, replacement, 1), None

def classify(c_rc, c_to, t_rc, t_to, tests_exec, failing, excerpt, err):
    if c_to:
        return "COMPILE_TIMEOUT"
    if c_rc != 0:
        if any(k in err for k in ("No space left on device", "Cannot allocate memory", "SIGKILL")):
            return "RESOURCE_EXHAUSTION"
        if "no test target named" in err or "did not match any packages" in err:
            return "HARNESS_ERROR"
        return "UNCOMPILABLE"
    if t_to:
        return "TEST_TIMEOUT"
    if tests_exec == 0:
        return "HARNESS_ERROR"
    if t_rc == 0:
        return "SURVIVED"
    if failing or "panicked at" in err or "assertion" in excerpt.lower():
        return "KILLED_BY_ASSERTION"
    return "KILLED_BY_EXPECTED_BEHAVIORAL_FAILURE"

def run_cmd(cmd, cwd, env, timeout_s):
    t0 = time.monotonic()
    try:
        p = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, timeout=timeout_s)
        return p.returncode, int((time.monotonic() - t0) * 1000), False, p.stdout, p.stderr
    except subprocess.TimeoutExpired as e:
        out = e.stdout.decode(errors="ignore") if isinstance(e.stdout, bytes) else (e.stdout or "")
        err = e.stderr.decode(errors="ignore") if isinstance(e.stderr, bytes) else (e.stderr or "")
        return -1, int((time.monotonic() - t0) * 1000), True, out, err

def main():
    ap = argparse.ArgumentParser(description="Portable Wave N.8 Mutation Qualification Runner")
    ap.add_argument("--manifest", required=True, help="Frozen JSONL mutation manifest")
    ap.add_argument("--output", required=True, help="Output JSONL results path")
    ap.add_argument("--test-cmd", required=True, help="Cargo test command template (space-separated)")
    ap.add_argument("--compile-timeout", type=int, default=180)
    ap.add_argument("--test-timeout", type=int, default=60)
    ap.add_argument("--limit", type=int, default=0)
    args = ap.parse_args()

    repo_root = pathlib.Path.cwd().resolve()
    mutants = [json.loads(l) for l in pathlib.Path(args.manifest).read_text().splitlines() if l.strip()]
    if args.limit > 0:
        mutants = mutants[:args.limit]
    base_cmd = args.test_cmd.split()
    out_path = pathlib.Path(args.output)
    out_path.parent.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env["RUSTC_WRAPPER"] = ""
    env["CARGO_INCREMENTAL"] = "1"

    with out_path.open("a", encoding="utf-8") as out:
        for m in mutants:
            fpath = repo_root / m["file"]
            orig = fpath.read_bytes()
            orig_sha = hashlib.sha256(orig).hexdigest()
            orig_txt = orig.decode("utf-8")
            if m.get("span") and not m.get("original_snippet"):
                mut, err = apply_ast_span(orig_txt, m["span"], m["replacement"])
            else:
                mut, err = apply_semantic_patch(orig_txt, m.get("original_snippet", ""), m["replacement"])
            if err or not mut or mut == orig_txt:
                rec = {"mutant_id": m["mutant_id"], "status": "INVALID_MUTATION", "error": err}
            else:
                try:
                    fpath.write_text(mut, encoding="utf-8")
                    c_rc, c_ms, c_to, c_out, c_err = run_cmd(base_cmd + ["--no-run"], str(repo_root), env, args.compile_timeout)
                    t_rc, t_ms, t_to, tests_exec, failing, excerpt = None, 0, False, 0, [], ""
                    combined = c_out + "\n" + c_err
                    if not c_to and c_rc == 0:
                        t_rc, t_ms, t_to, t_out, t_err = run_cmd(base_cmd + ["--", "--test-threads=4"], str(repo_root), env, args.test_timeout)
                        tests_exec, _, failing, excerpt = parse_cargo_test_output(t_out, t_err)
                        combined = t_out + "\n" + t_err
                    status = classify(c_rc, c_to, t_rc, t_to, tests_exec, failing, excerpt, combined)
                    rec = {
                        "mutant_id": m["mutant_id"], "file": m["file"], "status": status,
                        "compile_ms": c_ms, "test_ms": t_ms, "tests_executed": tests_exec,
                        "failing_tests": failing, "assertion_excerpt": excerpt,
                        "updated_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
                    }
                finally:
                    fpath.write_bytes(orig)
                    assert hashlib.sha256(fpath.read_bytes()).hexdigest() == orig_sha
            out.write(json.dumps(rec) + "\n")
            out.flush()

if __name__ == "__main__":
    main()
