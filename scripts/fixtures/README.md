# Offline CLI smoke fixtures

Run the release binary through the real CLI:

```sh
python3 scripts/smoke-free-only.py --binary target/release/gottem
```

The default `--dns-mode fixture` requires Linux, a dynamically linked executable,
Python 3, and a C compiler (`cc`, or select another executable with `--cc`). The
script compiles `public_target_dns.c` into a temporary shared library and sets
`LD_PRELOAD` only for its isolated subprocesses. The library and all test state
are removed when the script finishes. It does not edit `/etc/hosts`, resolver
configuration, the production binary, or Gottem's public-target policy.

The resolver returns the simulated public address `93.184.216.34` for the exact
hostname `example.com`. Other hostnames fail without DNS traffic; numeric
addresses still work. Gottem executes its normal public-address check against
this answer. The address is never contacted: every provider URL points to the
Python fixture server at `127.0.0.1`, and the shim rejects non-loopback socket
connections. A startup probe checks this restriction using an invalid socket
descriptor before checking the resolver, so the probe cannot send a packet.

CLI subprocesses receive a minimal environment without real provider keys,
proxy settings, user configuration locations, or inherited preload libraries.
The test creates its own quota configuration, route definitions, and JSON state.
Its result prints `dns_mode`, `simulated_dns`, the connection restriction, and
the counted local API requests, so simulated DNS is explicit in test evidence.

`--dns-mode system` skips the Linux shim for a deliberate real-DNS check or for
other platforms. That mode requires working DNS for `example.com`; provider
fixtures remain local. It does not provide the shim's connection restriction.
