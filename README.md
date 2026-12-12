# ZephyrProxy

A Growtopia MITM proxy written in Rust. It sits between the game client and the real server: it reads, forwards, and can modify packets in both directions, with extra in-game commands on top.

```
Growtopia.exe ──HTTPS──> ZephyrProxy :443    ──HTTPS──> www.growtopia1.com  (server_data.php)
Growtopia.exe ──ENet───> ZephyrProxy :17091  ──ENet───> real server / sub-servers
```

## Features

- HTTPS `server_data.php` bridge + ENet bridge, including sub-server redirects (`OnSendToServer`)
- SOCKS5 upstream for HTTPS login, ENet UDP, and telemetry (`socks5h`, DNS handled by the proxy)
- Optional ltoken login — no password typing, the token is never logged
- Terminal console (TUI): live status, log tail, and a command line with tab completion
- In-game commands: `/warp`, `/tp`, `/spin`, `/vendfind`, `/scan`, `/collect`, `/autosurg`, `/crime`, `/socks`, and many more — type `/proxyhelp` in game, or see [COMMANDS.md](COMMANDS.md) for the full list with aliases

## Build

Needs stable Rust:

```bash
cargo build --release
```

Output: `target\release\zephyrproxy.exe`. `config.toml` and the `certs/` folder (local CA) are created automatically on first run.

## Running

1. Once only, trust the local CA in the current Windows user store (a Windows approval dialog will be shown):

   ```bash
   zephyrproxy cert install
   ```

2. Run it:

   ```bash
   zephyrproxy
   ```

   It asks for administrator permission (UAC), writes the hosts block, and starts the proxy by itself — there is no Start button. If `system.launch_game = true` in the config, Growtopia opens automatically. Log in as usual.

3. Stop it by typing `quit` in the console or pressing Ctrl+C. The hosts file is restored.

Leftover hosts entries after a crash can be cleaned up manually:

```bash
zephyrproxy hosts remove
zephyrproxy cert uninstall   # remove the CA from the Windows user store
```

## Configuration (`config.toml`)

Created automatically on first run. The settings you will change most:

| Key | Default | Description |
|---|---|---|
| `login.ltoken` | empty | Growtopia ltoken. Treat it like a password: never share it |
| `upstream.socks5` | empty | Upstream SOCKS5, e.g. `socks5h://user:pass@host:1080` |
| `upstream.socks5_udp` | `true` | Route ENet UDP through the SOCKS5 UDP relay (disable only for TCP-only proxies) |
| `system.launch_game` | `false` | Launch Growtopia automatically when the proxy starts |
| `system.manage_hosts` | `true` | Edit the hosts file automatically (disable to manage hosts yourself) |
| `report.enabled` | `true` | Send telemetry (vends, spins, errors) to the web panel; GrowID, tokens and chat are never sent |

## Console

| Command | Description |
|---|---|
| `help` / `help all` | Console commands / every in-game command |
| `status` | Connection, session and feature summary |
| `quit` | Stop the proxy and restore the hosts file |

Anything else typed in the console is forwarded to the proxy exactly like an in-game command (e.g. `warp WORLD`, `spin csn`).

## Android

An Android version (VPN-based traffic interception, no root) lives in
[`android/`](android/) — see [ANDROID.md](android/ANDROID.md). It is an
early scaffold: packet capture/relay and logging work, HTTPS interception
and the in-game commands are not ported yet.

## iOS

An iOS version (packet-tunnel interception) lives in [`ios/`](ios/) — see
[ios/IOS.md](ios/IOS.md). GitHub Actions builds an unsigned IPA you can
sideload; actually running the tunnel needs a paid Apple Developer account
(Apple restricts the Network Extension entitlement to paid accounts).

## Test

```bash
cargo test
```

## Note

This tool may violate Growtopia's terms of use. You are responsible for any consequences, including the risk of your account being banned.

## Credits

This project was originally created by [Serhatz](https://github.com/Serhatz/gtproxy). This repository is only an edited and further-developed version of their work.

License: MIT — see `LICENSE`.
