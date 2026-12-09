#!/usr/bin/env python3
"""Exercise the real CLI against local provider fixtures, never paid APIs.

Default Linux mode simulates example.com's public DNS answer in test-only
subprocesses and permits only loopback connections. The production DNS policy
still runs unchanged. A temporary C shim requires a C compiler and a dynamically
linked binary. Use --dns-mode system on other platforms or to check real DNS.
The fixture server returns all content locally; it never fetches the source URL.
Run: python3 scripts/smoke-free-only.py --binary target/release/gottem
"""

import argparse
import datetime as dt
import http.server
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import threading


def subprocess_environment(folder, dns_mode, compiler):
    # Do not forward provider keys, proxies, user config locations, or an
    # existing LD_PRELOAD into the test process.
    environment = {"PATH": os.environ.get("PATH", os.defpath), "LANG": "C.UTF-8"}
    if dns_mode == "system":
        return environment
    if not sys.platform.startswith("linux"):
        raise RuntimeError("Fixture DNS requires Linux; use --dns-mode system on this platform.")
    source = pathlib.Path(__file__).resolve().parent / "fixtures" / "public_target_dns.c"
    library = folder / "public_target_dns.so"
    subprocess.run([
        compiler, "-shared", "-fPIC", "-O2", "-Wall", "-Wextra", "-Werror",
        "-Wl,-z,defs", str(source), "-o", str(library), "-ldl",
    ], env=environment, check=True, capture_output=True, text=True, timeout=30)
    environment["LD_PRELOAD"] = str(library)
    # First prove the shim is loaded using an invalid socket descriptor: even
    # a broken shim cannot send a packet. Then check the exact simulated answer.
    probe = r'''
import ctypes, errno, socket, struct
address = struct.pack("=H", socket.AF_INET) + struct.pack("!H", 443) + socket.inet_aton("93.184.216.34") + bytes(8)
buffer = ctypes.create_string_buffer(address)
libc = ctypes.CDLL(None, use_errno=True)
libc.connect.argtypes = [ctypes.c_int, ctypes.c_void_p, ctypes.c_uint]
assert libc.connect(-1, buffer, len(address)) == -1
assert ctypes.get_errno() == errno.EACCES, "loopback-only fixture was not loaded"
answers = {row[4][0] for row in socket.getaddrinfo("example.com", 443, type=socket.SOCK_STREAM)}
assert answers == {"93.184.216.34"}, answers
try:
    socket.getaddrinfo("other.invalid", 443)
except socket.gaierror:
    pass
else:
    raise AssertionError("fixture unexpectedly resolved another hostname")
'''
    subprocess.run([sys.executable, "-c", probe], env=environment, check=True,
                   capture_output=True, text=True, timeout=5)
    return environment


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=pathlib.Path)
    parser.add_argument("--dns-mode", choices=("fixture", "system"), default="fixture",
                        help="fixture: isolated Linux DNS/socket shim (default); system: real DNS")
    parser.add_argument("--cc", default="cc", help="C compiler executable for fixture mode")
    args = parser.parse_args()
    binary = str(args.binary.resolve(strict=True))
    calls = {"/fail": 0, "/ok": 0}

    class Fixture(http.server.BaseHTTPRequestHandler):
        def do_GET(self):
            if self.path not in calls:
                self.send_error(404)
                return
            calls[self.path] += 1
            body = b"provider failed" if self.path == "/fail" else b"[]"
            self.send_response(500 if self.path == "/fail" else 200)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, *_args):
            pass

    server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory(prefix="gottem-smoke-") as folder:
            folder = pathlib.Path(folder)
            environment = subprocess_environment(folder, args.dns_mode, args.cc)
            routes = folder / "routes.toml"
            quotas = folder / "quotas.toml"
            domain = folder / "domain-state.json"
            now = dt.datetime.now(dt.timezone.utc).replace(microsecond=0)
            start = now.replace(hour=0, minute=0, second=0, microsecond=0)
            stamp = lambda value: value.isoformat().replace("+00:00", "Z")
            routes.write_text("\n".join(f'''
[[route]]
id = "fixture.{name}"
adapter = "direct_http"
endpoint = "http://127.0.0.1:{server.server_port}/{name}"
tier = 4
cost = 1
timeout_ms = 1000
[route.parse]
kind = "raw_text"
''' for name in ("fail", "ok")))
            quotas.write_text(f'''
version = 1
allow_paid = false
route_order = ["fixture.fail", "fixture.ok"]
[[accounts]]
id = "fixture-main"
provider = "fixture"
product = "local-test"
enabled = true
kind = "free_recurring"
unit = "requests"
limit = 100
initial_remaining = 100
hard_cap_verified = true
verified_at = "{stamp(now)}"
billing_timezone = "UTC"
period_start = "{stamp(start)}"
reset_at = "{stamp(start + dt.timedelta(days=1))}"
reset_policy = "daily_utc"
''' + "\n".join(f'''
[[routes]]
id = "fixture.{name}"
account = "fixture-main"
enabled = true
max_units = 1
''' for name in ("fail", "ok")))

            def run(args, success=True):
                result = subprocess.run([binary, *args], env=environment,
                                        capture_output=True, text=True, timeout=15)
                report = json.loads(result.stdout)
                assert report["schema_version"] == 1, report
                assert report["ok"] is success, report
                assert (result.returncode == 0) is success, result.stderr
                return report

            fetch = ["--config", str(routes), "fetch", "https://example.com/", "--free-only",
                     "--quota-config", str(quotas), "--domain-state", str(domain),
                     "--allow-host", "example.com", "--timeout-ms", "10000", "--expect", "json"]
            for failure in range(1, 4):
                report = run(fetch)
                assert report["content"] == "[]", report
                assert [a["route"] for a in report["attempts"]] == ["fixture.fail", "fixture.ok"]
                assert report["attempts"][0]["domain_health"]["consecutive_failures"] == failure
                assert report["budget_spent_milli"] == 2
            report = run(fetch)
            assert report["attempts"][0]["status"] == "domain_blocked", report
            assert report["attempts"][0]["dispatched"] is False
            assert report["budget_spent_milli"] == 1
            assert calls == {"/fail": 3, "/ok": 4}, calls
            balances = run(["quotas", "status", "--quota-config", str(quotas)])
            assert balances["accounts"][0]["spent_or_reserved"] == 7, balances
            status = run(["domains", "status", "--domain-state", str(domain), "--route", "fixture.fail"])
            assert status["entries"][0]["blocked"] is True
            reset = run(["domains", "reset", "--domain-state", str(domain), "--host", "example.com", "--route", "fixture.fail"])
            assert reset["reset_pairs"] == 1
            report = run(fetch)
            assert report["attempts"][0]["domain_health"]["consecutive_failures"] == 1
            status = run(["domains", "status", "--domain-state", str(domain), "--route", "fixture.fail"])
            assert status["entries"][0]["total_failure"] == 4
            assert status["entries"][0]["blocked"] is False

            # Input validation and incompatible modes must not hit even the fixture.
            before = dict(calls)
            rejected = run(["fetch", "http://127.0.0.1/", "--free-only", "--allow-host", "example.com"], False)
            assert rejected["error"]["code"] == "invalid_input"
            rejected = run([*fetch, "--mode", "race"], False)
            assert rejected["error"]["code"] == "invalid_input"
            assert calls == before

            # Losing initialized state must not silently clear a domain block.
            domain.unlink()
            rejected = run(fetch, False)
            assert rejected["error"]["code"] == "domain_state_error", rejected
            assert calls == before
            print(json.dumps({"ok": True, "checks": [
                "real CLI JSON success and failure", "same-tier ordered fallback",
                "empty JSON is valid", "durable reservation accounting",
                "three errors block across process restarts", "blocked route spends no credit",
                "manual reset retains lifetime counts", "private target and race rejected",
                "missing initialized journal fails closed"
            ], "dns_mode": args.dns_mode,
                "simulated_dns": {"example.com": "93.184.216.34"} if args.dns_mode == "fixture" else None,
                "connections": "loopback_only" if args.dns_mode == "fixture" else "local_provider_fixtures",
                "local_provider_requests": calls}, indent=2))
    finally:
        server.shutdown()
        server.server_close()
        thread.join()


if __name__ == "__main__":
    main()
