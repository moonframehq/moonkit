"""Exercise Moltis's Unix helper against two offline Cargo Git pins."""

import argparse
import itertools
import os
import shlex
import shutil
import signal
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

UPSTREAM = "https://github.com/sheprd-labs/sheprd"
OLD = "137fec72cbeac8459009d87b2e22e0b7b372b632"
CURRENT = "dce6736ab1dd5df3233f9ee2c37eb63567f972a8"


def replace_once(text, old, new):
    if text.count(old) != 1:
        raise ValueError(f"Review upstream change at {old!r}")
    return text.replace(old, new)


def manifest_for(source, revision):
    manifest = (source / "Cargo.toml.in").read_text()
    for marker in ("@RELAY@", "@TUNNEL@"):
        manifest = replace_once(
            manifest, f"path = {marker}", f'git = "{UPSTREAM}", rev = "{revision}"'
        )
    manifest = replace_once(manifest, 'path = "probe.rs"', 'path = "host.rs"')
    manifest = replace_once(
        manifest,
        '[[bin]]\nname = "moltis-relay-proof"',
        '[[bin]]\nname = "moltis-relay"',
    )
    return manifest + '\n[[bin]]\nname = "fixture"\npath = "fixture.rs"\n'


def build(root, moltis, revision, compiler):
    source = moltis / "scripts/relay-smoke"
    work = root / revision
    work.mkdir()
    print(f"Sheprd {revision} on Rust {compiler}", flush=True)
    (work / "Cargo.toml").write_text(manifest_for(source, revision))
    shutil.copyfile(source / "Cargo.lock", work / "Cargo.lock")
    wire = moltis / "crates/httpd/src/server/sheprd_wire.rs"
    shutil.copyfile(wire, work / wire.name)
    host = (source / "host.rs").read_text()
    fixture = (source / "fixture.rs").read_text()
    (work / "host.rs").write_text(host)

    def cargo(version, *args, expected=()):
        result = subprocess.run(
            ["cargo", "+" + version, *args, "--offline", "--quiet"],
            cwd=work,
            text=True,
            stderr=subprocess.PIPE,
            env=dict(
                os.environ,
                CARGO_NET_OFFLINE="true",
                CARGO_TARGET_DIR=str(work / "target"),
                CARGO_BUILD_JOBS="4",
                CARGO_PROFILE_DEV_STRIP="none",
                RUSTC_WRAPPER="",
                RUSTUP_AUTO_INSTALL="0",
            ),
        )
        if expected:
            if result.returncode == 101 and all(token in result.stderr for token in expected):
                print(f"Expected Rust {version} rejection:", *expected, flush=True)
                return
            print(result.stderr, file=sys.stderr)
            raise RuntimeError(f"Unexpected result for {version} {args}")
        if result.returncode:
            sys.exit(result.stderr)

    # Changing from paths to Git adds source IDs. Allow only the scratch lock to change.
    cargo(compiler, "tree", "--depth", "1")
    lock = tomllib.loads((work / "Cargo.lock").read_text())
    for name in ("sheprd-relay", "sheprd-tunnel"):
        pins = [p["source"] for p in lock["package"] if p["name"] == name]
        if pins != [f"git+{UPSTREAM}?rev={revision}#{revision}"]:
            raise RuntimeError(f"Unexpected {name} sources: {pins}")

    def rejected(version):
        minimum = "1.99" if revision == OLD else "1.100"
        expected = tuple(
            f"{name}@0.1.0 requires rustc {minimum}"
            for name in ("sheprd-relay", "sheprd-tunnel")
        )
        cargo(version, "check", "--locked", "--bin", "moltis-relay", expected=expected)

    rejected("1.91")
    if revision == CURRENT:
        rejected("1.99.0")
        cargo(
            compiler, "build", "--locked", "--bin", "moltis-relay",
            expected=("E0061", "stream::accept"),
        )
        host = replace_once(
            host, "incoming.session, keys, responder", "incoming.session, responder"
        )
        host = replace_once(
            host, "incoming.session,&keys,responder", "incoming.session,responder"
        )
        (work / "host.rs").write_text(host)
        fixture = replace_once(fixture, "tokio::io::DuplexStream", "stream::TunnelIo")

    (work / "fixture.rs").write_text(checked_peer(fixture))
    cargo(compiler, "build", "--locked", "--bins")
    return work / "target/debug/fixture"


def checked_peer(fixture):
    # Wait for the controller to observe Confirm before testing the permanent key.
    marker = '    println!("{:06}", pairing_code(&tunnel.hash));'
    refusal = """
    ensure!(lines.next_line().await?.as_deref() == Some("confirm"));
    ensure!(matches!(
        client_ws::dial(endpoint, &route, &dial).await,
        Err(client_ws::Error::Refused(sheprd_relay::wire::Status::Offline))
    ));
    println!("offline");
"""
    fixture = replace_once(fixture, marker, marker + refusal)

    # A malformed GraphQL POST to an admin endpoint could fail even with access.
    fixture = replace_once(
        fixture,
        '''let path = if op == "admin" {
            "/api/sheprd-relay/status"
        } else {
            "/graphql"
        };''',
        '''let (method, path, query) = if op == "admin" {
            ("GET", "/api/sheprd-relay/status", "")
        } else {
            ("POST", "/graphql", query)
        };''',
    )
    fixture = replace_once(fixture, "POST {path} HTTP/1.1", "{method} {path} HTTP/1.1")
    return replace_once(
        fixture,
        'response.starts_with("HTTP/1.1 4")',
        '''response.starts_with(match op.as_str() {
                    "admin" => "HTTP/1.1 403 ",
                    "anonymous" => "HTTP/1.1 401 ",
                    _ => anyhow::bail!("unexpected operation"),
                })''',
    )


def checked_driver(root, source):
    driver = root / "test_host.py"
    for module in ("build_host.py", "lifecycle.py", "run.py"):
        shutil.copyfile(source / module, root / module)
    approve = '                host.request(API, {"id": confirm["id"], "action": "approve"})'
    check = '''                send("confirm")
                if receive() != "offline":
                    raise RuntimeError("expected permanent-key refusal during confirmation")
'''
    driver.write_text(replace_once((source / driver.name).read_text(), approve, check + approve))
    return driver


def exercise(root, driver, daemon, host, peer):
    # test_host.py invokes one executable in two roles. Split them for mixed pins.
    wrapper = root / "loopback"
    wrapper.write_text(
        "#!/bin/sh\n"
        f'if [ -d "$1" ]; then exec {shlex.quote(str(peer))} "$1"; fi\n'
        f'exec {shlex.quote(str(host))} "$1"\n'
    )
    wrapper.chmod(0o700)
    with tempfile.TemporaryDirectory(dir=root) as home:
        profile = (
            '(version 1)(allow default)(deny network-outbound)'
            '(allow network-outbound (remote ip "localhost:*"))'
        )
        command = [
            "/usr/bin/sandbox-exec", "-p", profile,
            sys.executable, "-B", driver, daemon, "--fixture", wrapper,
        ]
        with subprocess.Popen(
            command, cwd=home, start_new_session=True,
            env={"HOME": home, "TMPDIR": home, "PATH": os.defpath, "NO_PROXY": "*"},
        ) as proc:
            try:
                if proc.wait(timeout=120):
                    raise RuntimeError("Moltis test_host.py failed")
            finally:
                if proc.poll() is None:
                    os.killpg(proc.pid, signal.SIGKILL)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("moltis", type=Path)
    parser.add_argument(
        "daemon", type=Path, help="Trusted GraphQL gateway built from this Moltis tree"
    )
    args = parser.parse_args()
    if sys.platform != "darwin" or not os.access("/usr/bin/sandbox-exec", os.X_OK):
        parser.error("offline relay checks require macOS with /usr/bin/sandbox-exec")
    moltis = args.moltis.resolve(strict=True)
    daemon = args.daemon.resolve(strict=True)
    builder = moltis / "scripts/relay-smoke/build_host.py"
    if f'REVISION = "{OLD}"' not in builder.read_text():
        parser.error("Moltis changed its reference pin")
    with tempfile.TemporaryDirectory(prefix="relay-check-") as directory:
        root = Path(directory)
        driver = checked_driver(root, moltis / "scripts/relay-smoke")
        fixtures = {
            "old": build(root, moltis, OLD, "1.99.0"),
            "current": build(root, moltis, CURRENT, "1.100.1"),
        }
        for host, peer in itertools.product(fixtures, repeat=2):
            print(f"{host} host, {peer} peer and relay", flush=True)
            exercise(root, driver, daemon, fixtures[host], fixtures[peer])


if __name__ == "__main__":
    main()
