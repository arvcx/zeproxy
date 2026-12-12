# ZephyrProxy command list

Total: **105 commands**, **77 aliases** (76 commands have an alias).

Type commands in chat with the configured prefix (`/` by default). Commands the proxy does not know are forwarded to the game server unchanged. Every command also works from the terminal console (with or without the prefix), except the console-only ones listed at the bottom.

| # | Command | Usage | Alias | Description |
|---|---|---|---|---|
| 1 | `/alias` | `` |  | list all short command aliases |
| 2 | `/proxyhelp` | `` | `/ph` | window with all proxy commands |
| 3 | `/proxy` | `` | `/px` | open the proxy status window |
| 4 | `/warp` | `<world>` | `/w` | go to a world (fast, 3 s cooldown) |
| 5 | `/back` | `` | `/b` | go to the previous world |
| 6 | `/relog` | `` | `/rl` | leave and rejoin this world |
| 7 | `/exit` | `` | `/ex` | leave to the world menu |
| 8 | `/logoff` | `` | `/lo` | log off to the login screen |
| 9 | `/logout` | `` | `/out` | same as logoff |
| 10 | `/spin` | `[csn\|qq\|reme]` | `/sp` | roulette checker settings, or set the game mode |
| 11 | `/dw` | `<amount>` |  | drop World Locks |
| 12 | `/dd` | `<amount>` |  | drop Diamond Locks (breaks/uses BGL when short) |
| 13 | `/db` | `<amount>` |  | drop Blue Gem Locks |
| 14 | `/daw` | `` |  | drop all your locks |
| 15 | `/dropall` | `[stop]` |  | drop every item (asks first) |
| 16 | `/dropall1` | `` |  | drop one of each item (asks first) |
| 17 | `/cd` | `<WL amount>` |  | drop a WL value, breaking locks if needed |
| 18 | `/balance` | `` | `/bal` | your locks and their WL total |
| 19 | `/inventory` | `` | `/inv` | inventory window |
| 20 | `/account` | `` | `/acc` | account window |
| 21 | `/change` | `` |  | Telephone: 100 DL -> 1 BGL automatically |
| 22 | `/setsave` | `<world>` | `/ssv` | set your save world |
| 23 | `/save` | `` | `/sv` | go to your save world |
| 24 | `/wrench` | `[pull\|kick\|ban\|off]` | `/wr` | wrenching a player pulls/kicks/bans |
| 25 | `/pullall` | `` | `/pa` | pull everyone in the world |
| 26 | `/kickall` | `` | `/ka` | kick everyone in the world |
| 27 | `/banall` | `` | `/ba` | ban everyone in the world |
| 28 | `/spam` | `[stop]` | `/sm` | auto spam window |
| 29 | `/country` | `<code\|off>` |  | change your flag (only you see it) |
| 30 | `/nick` | `<name>` |  | change your name (only you see it) |
| 31 | `/zep` | `` | `/zp` | Zephyr look: colourful name and Japanese flag |
| 32 | `/hide` | `[off]` |  | show every other player as Zephyr |
| 33 | `/skin` | `<code>` |  | change your skin colour (only you see it) |
| 34 | `/ui` | `[off]` |  | dialog background colour |
| 35 | `/news` | `` | `/nz` | show the Growtopia Gazette again |
| 36 | `/debug` | `` | `/dbg` | proxy internals: session, players |
| 37 | `/options` | `` | `/op` | options window (all switches) |
| 38 | `/autosave` | `` | `/asv` | keep settings between runs |
| 39 | `/sworld` | `[:door] [note]` | `/sw` | save the world you are in |
| 40 | `/list` | `[number]` | `/li` | saved worlds window, or warp to one |
| 41 | `/hideclothes` | `` | `/hc` | hide other players' clothes |
| 42 | `/hidename` | `[name]` | `/hn` | hide a player's name tag |
| 43 | `/ghost` | `` | `/gh` | reveal invisible players (mods/ghosts) |
| 44 | `/autopullpage` | `` | `/ap` | auto pull list window |
| 45 | `/autobanpage` | `` | `/abp` | auto ban list window |
| 46 | `/addpull` | `<name>` |  | add to the auto pull list |
| 47 | `/addban` | `<name>` |  | add to the auto ban list |
| 48 | `/banwords` | `` | `/bw` | ban whoever says a listed word |
| 49 | `/lp` | `` |  | pull the last pulled player again |
| 50 | `/me` | `` |  | send every chat line as /me |
| 51 | `/formalize` | `` | `/fm` | capitalise and punctuate your chat |
| 52 | `/calc` | `<expression>` | `/ca` | calculator, e.g. 25+50*2 |
| 53 | `/timer` | `` | `/ti` | start/stop an on-screen timer |
| 54 | `/pingalert` | `[ms\|off]` | `/pga` | warn when ping gets high |
| 55 | `/ping` | `` | `/p` | show game/proxy and proxy/server ping |
| 56 | `/server` | `` | `/srv` | show the server the proxy is connected to |
| 57 | `/uid` | `[name]` | `/id` | show netID/userID of a player (or yourself) |
| 58 | `/automsg` | `[message\|off]` | `/am` | whisper a greeting when someone joins |
| 59 | `/mods` | `` | `/md` | list active moderators from northgems.net |
| 60 | `/online` | `` | `/ol` | show the player count from northgems.net |
| 61 | `/nameping` | `[on\|off]` | `/np` | show your ping next to your name in game |
| 62 | `/spinstats` | `` | `/ss` | roulette statistics window |
| 63 | `/chat` | `<text>` | `/ct` | send a chat line or game command (e.g. /pull name) |
| 64 | `/vendfind` | `[item]` |  | search the vending machines seen in worlds |
| 65 | `/vend` | `<item>` | `/vd` | find vends on gtmart.shop and warp to one |
| 66 | `/crime` | `[on\|off\|status\|delay ms]` |  | break Crime In Progress blocks and play the fight |
| 67 | `/visual` | `title [text] \| item <name> [n] \| clear` | `/vis` | title tag and items only your client shows |
| 68 | `/ab` | `[on\|off\|<amount>]` | `/autobuy` | buy from a vend without the confirmation window |
| 69 | `/socks` | `<url\|host:port:user:pass> \| off \| test \| udp on\|off` | `/s5` | route all traffic through a SOCKS5 proxy |
| 70 | `/restart` | `` | `/rs` | restart the proxy (applies config.toml changes) |
| 71 | `/scan` | `[blocks\|bg\|float] [name]` | `/sc` | Growscan: blocks and floating items in this world |
| 72 | `/dlocal` | `[amount\|clear]` | `/dc` | fake Dirt drop only you can see |
| 73 | `/zoom` | `[level]` | `/z` | unlimited zoom on/off, or set a level |
| 74 | `/tp` | `[x y \| speed ms \| key combo]` | `/t` | click teleport on/off, go to a tile, or bind the trigger key |
| 75 | `/gs` | `` |  | Growscan shortcut |
| 76 | `/blocks` | `` |  | Growscan: world blocks |
| 77 | `/items` | `` |  | Growscan: floating items |
| 78 | `/vf` | `[item]` |  | vendfind shortcut |
| 79 | `/pvend` | `<item>` | `/pv` | walk to the cheapest vend selling it here |
| 80 | `/pfind` | `<item>` | `/pf` | walk to the closest floating item |
| 81 | `/tpto` | `<player>` | `/tt` | walk next to a player |
| 82 | `/collect` | `[now]` | `/col` | collect window: range, one item or all, auto collect |
| 83 | `/autocollect` | `` | `/auc` | collect window |
| 84 | `/ac` | `[on\|off\|1\|0\|enable\|disable]` |  | auto collect on/off (no argument toggles) |
| 85 | `/door` | `<door ID>` | `/dr` | go to a door of this world |
| 86 | `/admin` | `` |  | lock owners and who has access |
| 87 | `/locked` | `` |  | doors and their labels |
| 88 | `/vendcopy` | `` | `/vc` | copy this world's vend prices |
| 89 | `/roulette` | `` | `/rt` | roulette spin history |
| 90 | `/drophistory` | `` | `/dh` | who dropped and picked up what |
| 91 | `/track` | `` | `/tr` | others' drops and pickups in chat |
| 92 | `/hidelevel` | `` | `/hl` | hide "You need to be Level" text |
| 93 | `/minimal` | `` | `/ml` | hide proxy chat messages |
| 94 | `/record` | `[on\|off]` | `/rc` | record dialogs and messages to record_log.txt |
| 95 | `/capture` | `<on\|off\|status>` |  | save packet and dialog capture as JSONL |
| 96 | `/autosurg` | `[off\|assist\|auto\|next\|briefs\|food\|delay ms]` | `/as` | surgery help window: assisted or automatic |
| 97 | `/surgstats` | `[reset]` | `/st` | surgery statistics window |
| 98 | `/check` | `` | `/ck` | account: level, gems, untradeable items, active mods |
| 99 | `/chest` | `` | `/ch` | what the storage boxes in this world hold |
| 100 | `/render` | `[25\|50\|100\|open]` | `/rn` | save the world as a PNG picture |
| 101 | `/rndm` | `` | `/rd` | warp to a random world |
| 102 | `/re` | `` |  | run the last command again |
| 103 | `/fastdrop` | `` | `/fd` | drop the whole stack without asking |
| 104 | `/fasttrash` | `` | `/ft` | trash the whole stack without asking |
| 105 | `/log` | `[text\|game\|variant\|redact] [on\|off]` | `/lg` | show or toggle packet logging |

## Console-only commands

| Command | Description |
|---|---|
| `help` / `help all` | Console commands / every in-game command with usage |
| `status` | Connection, session and feature summary |
| `speed <1-500>` | Teleport step in ms per tile (same as `/tp speed`) |
| `key <combo>` | Teleport trigger key (same as `/tp key`) |
| `clear` | Clear the log panel (also Ctrl+L) |
| `quit` | Stop the proxy and restore the hosts file |

## Notes

- Alias `/tm` points to `/terminal`, which is not in the command table (legacy entry).

Generated from the `COMMANDS` and `ALIASES` tables in `src/proxy/commands.rs`.
