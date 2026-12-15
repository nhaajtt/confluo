<p align="center">
  <img src="app/app-icon.png" width="112" alt="Confluo: the element tile Co, number 16, on orange">
</p>

<h1 align="center">Confluo</h1>

<p align="center">
  <b>Every network you have, flowing into one download.</b><br>
  A download manager for Windows that splits one file over several connections and several
  networks at once, carries on after a crash, and tells you what is holding the speed back.
</p>

<p align="center">
  <a href="https://confluo.nhaajt.com"><b>Website</b></a> ·
  <a href="https://github.com/nhaajtt/confluo/releases/latest"><b>Download</b></a> ·
  <a href="#install">Install</a> ·
  <a href="#benchmarks">Benchmarks</a> ·
  <a href="#how-it-works-and-why">How it works</a>
</p>

<p align="center">
  <a href="https://github.com/nhaajtt/confluo/actions/workflows/ci.yml"><img src="https://github.com/nhaajtt/confluo/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://github.com/nhaajtt/confluo/releases/latest"><img src="https://img.shields.io/github/v/release/nhaajtt/confluo" alt="Latest release"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0a0a0c" alt="Windows 10 and 11">
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-ff7a45" alt="MIT licence"></a>
</p>

![The Confluo window during a download: three networks come in from the left, join, and fill two files on the right](docs/app-dark.png)

## Demo

![A link is pasted and three networks start to fill the file; a second link shares the current; Wi-Fi is cut off](docs/demo.gif)

The whole film: [`site/media/current.mp4`](site/media/current.mp4). It shows the app's own window with
sample files and networks behind it, made by [`film/record.mjs`](film/record.mjs), so the speeds in it
are examples. Measured speeds are under [Benchmarks](#benchmarks).

## What it does

- **Uses every network at once.** Each connection is pinned to its own adapter, so Ethernet,
  Wi-Fi and a phone hotspot carry the same file together. The faster one takes the larger share,
  and if one drops the others take over its part.
- **Adds connections only when they help.** It starts with 8, measures, and goes to 16 or 32 only
  if the speed follows. A server that refuses is asked again a second later, not hammered.
- **Carries on after a crash.** Twice a second it records which bytes are safely on disk. Killed
  11 times during a 1 GiB download in testing, the file still came out byte-exact.
- **Says what is slow.** The network path, a server capping each connection, a server refusing
  connections, the disk, or your own limit: the app names the one cause.
- **Takes downloads from the browser.** The companion extension hands downloads from Chrome, Edge
  or Firefox to the app over `127.0.0.1` only, with a pairing code that never leaves the PC.
- **Small.** A 3 MB installer, ready about half a second after launch, no account, no ads,
  no telemetry.

## Screenshots

| One file, opened | Light theme |
|---|---|
| ![One file opened: where its data is being written, what holds it back, the last minute, and what each network brought](docs/one-file.png) | ![The same window in the light theme](docs/app-light.png) |

The download page, [confluo.nhaajt.com](https://confluo.nhaajt.com):

![The download page: install command and download button](docs/site.png)

## Install

One line, pasted into PowerShell (5.1 or 7), no admin rights needed:

```powershell
irm https://confluo.nhaajt.com/install.ps1 | iex
```

It downloads the installer, checks its SHA-256 and installs for your user only: the app with
everything it uses, an icon on the desktop, and the command `confluo` in new terminals. Run it again
to update. The same installer is in the [latest release](https://github.com/nhaajtt/confluo/releases/latest)
for machines that can't run the command; opened from a browser, Windows asks about it first, because it
has no paid signing certificate.

Confluo is written in Rust with a Tauri shell. Windows is the tested platform; the engine also
builds and passes its tests on Linux and macOS.

## Build and run

Needs Rust (stable, 1.88+), Node 22 and pnpm. On Windows the WebView2 runtime (part of Windows 11).

```sh
bash scripts/check.sh                  # every check CI runs: format, lint, tests, app types and build
cargo test --workspace                 # engine, bridge and test-server tests
cargo build --release -p confluo-cli      # target/release/confluo(.exe), the engine without a window

cd app
pnpm install
pnpm tauri dev                         # run the desktop app
pnpm run package                       # installer in target/release/bundle/nsis/
pnpm typecheck && pnpm lint
```

Command line:

```sh
confluo get https://example.com/big.iso -o D:\Downloads
confluo get <link> <mirror-link> --checksum sha256:<hex>
confluo get <link> -i "Ethernet" -i "Wi-Fi"     # use exactly these interfaces
confluo interfaces
```

Ctrl-C pauses; running the same command again continues.

Browser extension: load the `extension/` folder as an unpacked extension, then paste the pairing
code from Confluo (Setup, Browser) into the extension.

Download page: `node site/prepare.mjs [https://your.domain]` assembles `site/dist/` (the page, the
installer, its SHA-256 and `install.ps1` with both filled in), ready to upload to any static host.

## Layout

| Path | What it is |
|---|---|
| `crates/confluo-net` | Interface discovery, sockets pinned to an interface, change notifications |
| `crates/confluo-engine` | Probe, scheduler, connection tuner, disk writer, journal, download list |
| `crates/confluo-bridge` | Loopback service the browser extension talks to |
| `crates/confluo-cli` | `confluo` command |
| `crates/confluo-testsrv` | File server that misbehaves on purpose (caps, drops, stalls, no ranges, expiring links) |
| `app/` | Desktop app (Tauri 2, SolidJS) |
| `extension/` | Browser extension (Manifest V3) |
| `extension/test/` | Drives the unpacked extension in real Chromium and Firefox against the real app |
| `site/` | Download page (English and Vietnamese) and the PowerShell install script |
| `film/` | Records the film and pictures of the window, with sample files behind it |
| `bench/` | Benchmark harness, kill-and-outage soak, results |
| `scripts/check.sh` | Every check in one command (CI runs it too) |

## How it works, and why

**Sockets are pinned to the interface, not to an address.** Windows uses `IP_UNICAST_IF`, Linux
`SO_BINDTODEVICE`, macOS `IP_BOUND_IF`. Binding only the source address leaves the routing table in charge, so with two default
routes everything can leave through one adapter. Evidence here: a Confluo connection pinned to an
adapter with no route to the server fails with "network unreachable" instead of quietly going out
through another adapter.

**Few long requests.** Every new range request makes the server restart TCP slow start, and some
servers count requests (one public mirror answered HTTP 429 to an earlier design that used many
medium-sized ranges). So the probe itself asks for the whole file and its response becomes the
first data stream; other connections are opened while the probe is in flight; each connection then
takes a share of the remaining bytes in proportion to its measured speed. A connection that
finishes early takes over the tail of the slowest one.

**The number of connections is measured, not assumed.** The tuner starts with 8, waits for the
speed to level off, and adds connections only while that buys at least 10% more speed; a jump of
60% or more is accepted a quarter of a second after it shows, without waiting out the full second.
It gives connections back when they bought nothing, holds still under a speed limit you set, and
lowers a ceiling when the disk falls behind or the server refuses. A refusal says little about
where the limit is (several connections are usually refused in the same instant), so the ceiling is
tested with one extra connection a second later, and each test that is refused again doubles the
wait up to a minute. A server that counts requests (HTTP 429) is tested every 15 s at most.

**A stuck connection cannot hold the end of the file.** A connection reports its speed at least
twice a second. One that reports nothing for two seconds, or would need more than five seconds for
a small remainder, has the rest of its range handed to a faster connection.

**One writer, one file handle, bounded queue.** A slow disk slows the sockets instead of filling
memory. Space is reserved without zero-filling (sparse on NTFS, `fallocate` on Linux).

**The journal never claims bytes that are not on disk.** Twice a second the file is flushed
and then the list of completed byte ranges is replaced atomically. After a crash, exactly those
ranges are kept.

**Honest about limits.** Each download shows what holds it back: the network path, a per-connection
cap, a server refusing connections, a server that cannot resume, the disk, or your own limit. If two
interfaces share one router the app says that adding them up cannot help.

**Decisions on technology.** Rust for the engine because interface pinning needs raw socket options
and because the measured CPU and memory cost of an Electron main-process engine is high (see below).
Tauri for the shell because the system WebView makes the installer 3 MiB. HTTP/2 is not used on
purpose: it multiplexes everything over one TCP connection, which defeats both per-interface
routing and parallel flows.

## Safety

- The window can only call a fixed set of commands. It names downloads by id; it never passes a
  file path to open or delete.
- Server-supplied file names are reduced to a plain name; nothing can be written outside the
  download folder (tested with `..\..\` names).
- Cookies and credentials are sealed with Windows DPAPI before being saved; on other systems they
  are not saved at all. They go only to the origin of the link you gave: not to another host or
  port after a redirect, and never from HTTPS down to HTTP.
- A redirect from a public site to this computer or to a private, link-local, shared (100.64/10)
  or IPv4-mapped address is refused. What counts is the address each connection really reaches, so
  a public name that resolves to a private address is refused too. A link that itself points at a
  machine nearby (`http://nas/...`) may still be redirected within the local network.
- Finished files carry the Mark of the Web, so Windows checks them on opening (SmartScreen, Office
  Protected View) exactly like a browser download. The mark holds the address without credentials
  or query.
- The resume journal next to a partial file names the link by a SHA-256 digest, so signed links and
  passwords never sit in the download folder.
- The browser bridge listens on `127.0.0.1` only and refuses requests with a web `Origin` or a wrong
  `Host` (DNS rebinding). The extension never sends the pairing code: it checks that the listener
  can sign a random number with the code (so another program on that port gets nothing), and signs
  each offer, with a timestamp, using HMAC-SHA256. Without a secret, any local program could do the same.
  A caller that stops sending halfway is dropped after ten seconds.
- File names from servers lose path separators, reserved Windows names and invisible characters
  that reorder text (so `exe.pdf` tricks do not survive).
- The saved list is written whole and flushed before it replaces the old one. On load, limits in it
  are clamped, an unreadable list is set aside as `downloads.json.unreadable`, and a path in it is
  only deleted or opened inside the download's own folder.
- With a VPN active, automatic mode leaves routing to the system so traffic does not go around the
  VPN. Choosing an adapter by hand overrides that, and the app says so.

## Proof of what you got

Under a finished file Confluo says what was shown about it, by whom, and no more. It never says
"safe".

- "Matches the checksum you entered" - your own checksum.
- "Matches the hash <store> lists for this file" - a store's own index (GitHub release digests,
  Hugging Face file lists, PyPI, npm) agrees with the file.
- "Matches the hash listed in <list> ... That shows the whole file arrived, not who made it" - a
  `Repr-Digest` header, `<file>.sha256`, `SHA256SUMS` or a Metalink on the same server. The same
  server states both the file and the hash, so this proves a complete transfer, not an honest
  publisher.
- "Matches the hash listed in <list> on <host>, which is not the server that sent the file (<mirror>)" -
  the list says something about the copy that arrived (a distribution's redirector and its mirrors).
  "The same server states both" appears only when it is so for every server that sent bytes.
- "Does not match the hash listed in ..." - a list beside the file disagrees. The file is kept (a list
  can be stale). Your own checksum, a `Repr-Digest` mismatch, or a digest a store makes from the file
  itself (GitHub, PyPI, npm, Hugging Face; the store is asked once more first) fail the download and
  keep the file as `<name>.does-not-match`.
- "Not checked: ..." - a lookup could not run (offline, the server did not answer, a store refused
  the question because its allowance for your address is used up). It is never shown as passed, and
  "Nothing to check it against." (nothing was found) is not shown next to it, because nobody knows.
- A Metalink with piece hashes (RFC 5854) makes repair by piece possible: the pieces of the finished
  file are checked, only the bad ones are fetched again from another address, and the address that
  sent bad pieces is named. A file that already matches a checksum you entered, the server's digest or
  a whole-file hash is not taken apart. Repair gives up after three pieces in a row that no address
  delivers, and a list that disagrees with more than half of the pieces is called out of date and
  nothing is fetched.
- How the connections were encrypted counts only connections that brought bytes of the file, and is
  kept across a pause. Where an earlier version left no tally, the sentence says that for the part
  fetched before the pause it is not known.

### Who made it

A signature says who made a file, never whether the program is harmless. The sentence says exactly
what was shown and by whom. A file without a signature is normal and gets no warning.

- "Signed by <name>, as Windows checked it." - a Windows program or installer (`.exe`, `.dll`,
  `.msi`, `.msix`, `.appx`, `.cab`, `.sys`, `.ps1` and a few more) carries an Authenticode signature
  that Windows' own check (`WinVerifyTrust`, the PC's trust store) accepts, revocation included. The
  name is the one the certificate states (its organisation, else its common name), with control and
  direction characters removed. Windows runs with no window, on its own thread, for at most 25
  seconds plus one second for every 50 MiB of the file (it reads the whole file), on the finished
  file only; the file is never run. The file is marked "from the Internet" before it gets its final
  name, counts as finished as soon as it is in place (the row says "Checking who made the file"
  until the lines below are known; a stop in that time never starts a second download), and stays
  free to be moved, renamed or opened meanwhile. With "Look for published hashes and
  signatures" on, Windows may ask the certificate authority whether the certificate was revoked
  (through its own network settings, which are not Confluo's proxy); with it off, Windows may use
  only what its own cache already holds.
- "It carries a signature by <name>, but the file does not match it: the bytes were changed after
  it was signed, or the file is damaged." - a plain warning. So is a certificate that was revoked,
  and Windows saying it does not trust the publisher of the signature (that is an answer, not a gap).
- "It carries a signature that names itself <name>, but no authority Windows trusts stands behind
  it." - anyone can write any name into a certificate; without an authority Windows trusts (or with
  an expired certificate nothing time-stamps) the name is never worded as "signed by".
- "Not checked: it carries a signature ..., but <reason>" - the signer cannot be checked now: the
  revocation server cannot be reached, the certificate gives no way to check revocation. Never
  shown as passed.
- "Built by the repository <owner/name> on GitHub, as its Sigstore attestation shows." - for a link
  to a GitHub release of `owner/name`, GitHub lists an attestation for the file's SHA-256, or a
  `<file>.sigstore.json` lies beside it, it checks out, and its statement is a build provenance
  (SLSA, predicate type `https://slsa.dev/provenance/v1` or `v0.2`). A workflow can attest anything
  about a file (tested, scanned, listed), so any other statement is worded "Attested by a workflow of
  the repository <owner/name> on GitHub (statement type <type>) ... the statement does not say the
  workflow built this file", and a signature over the bare file, with no statement, "Signed by a
  workflow of the repository ...". Up to eight attestations are looked at; "Built by" wins.
- "Published in release <tag> of the repository <owner/name> on GitHub, as GitHub's own signed
  release record shows." - the same, when the record is GitHub's own release attestation (signed by
  `dotcom.releases.github.com`, naming `pkg:github/<owner>/<name>@<tag>`); said as well as "Built
  by" when both are there. It says where the file was published, not how it was built. When the
  link names another tag than the record (an old file under a new name), it is "Not checked: ... not a
  proof for this link".
- "Signed with the key you entered." (or "... the key you pinned for <site>") - a `<file>.minisig`
  beside the file, checked with a minisign public key you gave for this download
  (`--minisign-key`, or the key field of the download) or pinned for that site in Setup. No key, no
  check: a signature that a stranger put next to a file says nothing about who should have made it.
  With a key the signature file is always asked for (in every file of a folder, however many had
  none); if the signature does not hold, the file is kept as `<name>.does-not-match` like with a
  wrong checksum, checked before it gets its name. With lookups switched off and a key given, the row
  says it was not checked and why.
  Signatures over the BLAKE2b hash of the file and the post-quantum SLH-DSA ones of minisign 2 are
  read; the old format that signs the whole file in memory is "not checked: made in minisign's old format,
  which Confluo does not read". The trusted comment in a
  signature is never shown.

What is accepted as an identity for Sigstore, and nothing else: the bundle's signing certificate was
issued to a GitHub Actions run (issuer `https://token.actions.githubusercontent.com`) whose source
repository is the one the link names (`https://github.com/<owner>/<name>`, compared without regard
to case), by a workflow under `.github/workflows/`; the certificate chains to the Sigstore public
root that this program carries, its transparency-log entry checks, and the bundle was made for
exactly the bytes of this file (their SHA-256). A valid bundle for another file ("the bundle is for
other bytes", a plain warning), another repository or a person's identity, an unknown issuer or a
bundle that cannot be checked is never shown as a proof for this file; it is worded as "Not checked"
with the reason. A bundle beside a file from any other link is only ever "Not checked", because
nothing in that link says who should have signed it. Any workflow of the named repository counts;
the link does not name one. Attestations of private repositories use GitHub's own root, which this
version does not carry.

Two Sigstore roots are part of the program, copied on 2026-12-14 from the trusted roots their
operators publish through TUF (the Sigstore public-good instance, `tuf-repo-cdn.sigstore.dev`, and
GitHub's own instance, `tuf-repo.github.com`; each file's SHA-256 equals the one listed in the
operator's signed targets metadata that day), and the SHA-256 of each is checked before every use;
nothing is fetched at run time. Bundles of the public-good instance need the transparency-log entry
and the certificate time-stamp; GitHub's instance keeps no public log, so a bundle of it is accepted
only with its certificate chain to GitHub's root and a time-stamp that GitHub's time-stamping
authority signed and that checks. It is
renewed with a new version of Confluo (the file is `crates/confluo-engine/assets/sigstore-trusted-root.json`,
its hash is in `proof/sigstore.rs`). When Sigstore changes its keys after a version was made, a
newer bundle does not check against the old root: it is then "Not checked: ... did not check against
the Sigstore root this version carries (from 2026-12-14); a newer Confluo may carry newer keys" and
never passed.

### Which DNS server is asked

With two or more networks in use, Windows is asked for a site's address through the network the
connection leaves through (`DnsQueryEx` with that adapter's index), so each network can find the
server nearest to it. Confluo sends no DNS question of its own: Windows asks, and does what it does
for every program, so encrypted DNS (set for a network or for a server), a VPN's resolver, a
filter program, the Name Resolution Policy Table, the hosts file and Windows' cache all keep
working. Nothing is asked that the system does not already list for that network. Setup: "Ask
each network's own DNS servers" (on by default); off, every name goes to the system's resolver,
exactly as before.

- With one network in use nothing changes: the system resolver answers (the HTTPS record for
  Encrypted ClientHello is asked of Windows through that network, see below). On systems other
  than Windows the system resolver always answers.
- The system resolver answers instead, at once, for anything that is not a clean answer: no
  answer, a failure, "no such name", an address no server should name, more addresses than any
  real answer has, or a public name answered with an address inside the network (private,
  loopback, link-local, shared 100.64.0.0/10; judged like a redirect to such an address, unless
  the link itself started inside). It is also asked when the network has not answered after
  150 ms, and whichever answers first is used. A network is left alone for a minute only after
  three questions in a row got no answer at all; a name that does not exist is an answer, so
  unreachable sites do not count.
- Names of one label, `.local`, `.lan` and the other endings of home and company names are always
  the system's. With a proxy, no name of the link is looked up here at all; the proxy resolves it.
- What is asked: the name (A and AAAA) and, for an https link, its HTTPS record (type 65, RFC 9460)
  to find the server's Encrypted ClientHello keys. DNS over HTTPS of Confluo's own is not built;
  Windows offers it and Confluo obeys it.
- Gain: not measured. The test PC has one real network, so there is no number for how much time
  asking through each of two networks saves. What was shown is the mechanism: the same name asked
  through three adapters of the test PC gave an answer through the one with a DNS server, a timeout
  through an adapter without one, and an error through a disconnected one (test
  `windows_asks_through_the_interface_it_is_given`, and the per-network tests in
  `crates/confluo-engine/tests/dns.rs`). Encrypted DNS being obeyed rests on Windows' documented
  behaviour; it was not tried with an encrypted server on this PC.

### Encrypted ClientHello

When the HTTPS record of a server carries ECH keys (RFC 9849), Confluo gives them to rustls (the TLS
library it uses), and the name of the server travels inside the encrypted part of the hello, so the
network between you and the site cannot read which site the connection is for. What stays visible:
the server's address, and the DNS question that found it, unless your DNS is encrypted. If the
network blocks ECH or the keys are stale, the connection is made again without it and a download
that works without ECH still works; then the name was not hidden. This only happens when the HTTPS
record was found (so not behind a proxy and not with the setting off), only for the first handshake
of a connection. "GREASE" (an ECH extension sent to servers that published none) is not used: it
adds a field to every hello for no gain here. The row under a file says nothing about ECH; whether
it was used is not shown anywhere yet.

### What Confluo asks besides your link

Only while a file is downloading, and only when "Look for published hashes and signatures" is on
(Setup, on by default; `--no-lookups` on the command line):

- the host of your link: `<link>.sha256`, `SHA256SUMS` in the same folder, `<link>.meta4` or the
  Metalink named by the `Link` header of the answer;
- once per folder, not per file: a list is kept for ten minutes (at most 64 entries and 8 MiB), and a
  companion file that three files in a row of one folder did not have is not asked for again there;
- `<link>.sigstore.json` beside the file, and `<link>.minisig` when you gave a minisign key (always, in every
  file of a folder: a key is a check you asked for);
- for a link to a GitHub release, after the download, GitHub's list of attestations for the file's
  SHA-256 (`api.github.com/repos/<owner>/<name>/attestations/sha256:<hash>`: the hash and the
  repository the link names, nothing else), and the one to three bundles that answer names, which
  GitHub keeps on its storage (`*.blob.core.windows.net`, https only; the address carries GitHub's own
  signature, and any other host named there is ignored);
- for links to GitHub releases, Hugging Face, PyPI or npm, that store's own API (one answer covers
  every asset of a release):
  `api.github.com`, `huggingface.co`, `pypi.org`, `registry.npmjs.org`.

These requests carry no cookie, login, header or query of your link, are never followed to another
host, use your proxy, your metered-network choices and the "only post-quantum" setting, accept
documents of at most 512 KiB (4 MiB for a Metalink, 2 MiB for a store, 256 KiB for a signature or bundle, 1 MiB for an attestation list) and give up after a few
seconds, and never hold the download up: the download finishes without them if they are slow.
Everything a server sends back is treated as hostile: a hash is taken only from a line naming
exactly the downloaded file, a Metalink is read without any entity or DTD and its mirror
addresses are never used, and each parser has a fuzz target (`fuzz/`).

## Hand over: one file to another PC

Hand over gives one file from this PC to another PC that runs Confluo, over the networks they
share, with no account and no server in between. Pick the file in the window (or run
`confluo send <file>`), and you get a code. The other person pastes it into "Take a file" (or runs
`confluo receive`, which asks for the code so that it does not stay in the history of the
terminal), sees the name and size, and says yes or no before anything is saved.

- **Who can reach what.** Nothing listens until you make a code, and then only on the networks you
  ticked: by default the private addresses of real network cards; public addresses, VPNs and
  virtual adapters are left unticked, with the reason beside them. Never every address. The
  connection is TLS 1.3 with a post-quantum key exchange (`X25519MLKEM768`) and nothing else; a
  stranger who does not know the name derived from the code gets no byte back, and one who does
  must still prove he knows the secret inside the connection. The code works for one receiver, for
  15 minutes to begin, and the sender sees which address took the file. Whoever has the code can
  take the file once, so send it only to the person it is for.
- **What arrives is what was read.** Every piece carries its own BLAKE3 hash and is checked before
  it is written; a file counts as whole only when the disk has every piece, and the sender
  agrees on the hash over all of them. A stop by the person removes the part, as for a download.
- **Windows.** The first time, Windows asks whether to allow Confluo on the network; the rule it
  makes stays until you remove it. Confluo reads (and never changes) whether Windows calls a
  network public or private, and says so when it is public, because that is where the other PC
  is usually kept out. The PC is kept awake while a hand over or a download runs, and let go when
  none does.
- **Words.** The window is in English and Vietnamese (the language of the system chooses).

Measured on one PC with pretend links (127.0.0.x, 5 runs): 64 MiB over a 4 and a 2 MiB/s link reached 92 to 96 % of the sum of the two (5 runs, the aim was 85 %); with the fast link cut in the middle the file still arrived byte for byte, in 1.07 times what the slow link needs for the rest; with both cut it stopped with an error within 10 s; 2 GiB with no limit on loopback ran at 637 to 950 MiB/s on a quiet disk and at 100 to 250 MiB/s when the disk was busy (the aim of 1 GiB/s was not reached; the limit is writing the file to the disk and flushing it, which alone ran at 450 to 1,180 MiB/s here). Not tried: two real PCs over a real Wi-Fi and a cable.

## Is it what it says?

When a finished file is a program behind the name of a picture, a document, an archive or a film
(`invoice.pdf` that is a Windows program), the line under the file says so in one sentence, and
"Show in folder" asks once whether to go on. Nothing else is said: a text format taken for a similar
one, a spreadsheet that is really a zip, a wrong guess among documents stay silent. Archives are not
unpacked, nothing is run, nothing leaves the computer, and it is not a verdict on whether a file is
harmful: Windows' own scanner does that.

How: Google's Magika model (Apache-2.0, 3.1 MB of numbers, SHA-256 `a57bf3f1...`, made from the
makers' ONNX file with `scripts/kind-weights.py`) is part of the program, and its arithmetic is written
out in `crates/confluo-engine/src/kind_net.rs` (about 200 lines, no other library, no unsafe code). It is
loaded the first time a finished file has such a name (2 to 4 ms) and costs about 18 ms per file (189 files
read and judged in one run, main lane of a busy machine). It makes the program larger: the release build of the
command-line program grows from 5,632,000 to 8,873,984 bytes, of which 3.14 MB is the model's numbers.
The model's makers publish the answers of their own program for a set of examples; this arithmetic meets
them: features 9,261 of 9,261 exactly, 198 of 198 answers for files (three more belong to a sample file that
holds somebody's key and is not kept here), 141 of 141 answers for contents (labels exactly, scores
within 0.001); the test is `crates/confluo-engine/tests/magika_ref.rs`. Spoken only when the model is at least 95 %
sure.

Measured with `scripts/kind-eval.sh`: on 20,539 ordinary files with their usual names (490 extensions;
the installed Python 3.12 and 3.13, the Rust toolchain and its crate sources, Git for Windows and Node.js,
read only), of which 541 carry a name that could speak (png, svg, gif, jpg, zip, gz, pdf, ico, webp, tif,
bmp and more), nothing was said: 0 false alarms. On a made-up set of 189 harmless files in 27
kinds of names (jpg, png, pdf, docx, zip, rar, mp4, mkv ...) with 7 contents each, 135 were
found: all Windows program stubs, a real Windows program, Linux program stubs, command scripts and
PowerShell scripts (5 of 7 contents, every name). Not found: a made-up Windows shortcut header (the
model gave it 90.4 %, below the bar) and a made-up Mac header (the model does not take it for one).

## Look-alike addresses

An address written with letters of other alphabets so that it reads like a well-known name (a Cyrillic
"a" in `paypal.com`) is named under the finished file in one sentence. Only that: ordinary names in any
alphabet, with accents or not, pass in silence (tested with more than 200 such names in many alphabets),
and so do plain ASCII look-alikes (`paypa1.com`): a typo is not a disguise. The list of
well-known names is short (`crates/confluo-engine/src/lookalike.rs`).

## Benchmarks

Machine: Windows 11, i9-14900KS, 32 GB. Both apps download from `confluo-testsrv` on this machine's
LAN address, 7 runs each. The other downloader is an open-source Electron app, built from source with its own
build script and driven through its real window with Playwright. Reproduce with:

```sh
bench/.venv/Scripts/python bench/bench.py --ip <a LAN address of this machine> --runs 7
bench/.venv/Scripts/python bench/crash.py --ip <same> --runs 3
bench/.venv/Scripts/python bench/soak.py  --ip <same> --events 12
```

Raw output is in `bench/results/` (`20261111-043403` is the run quoted here). Times are seconds,
median with mean ± 95% confidence interval of the mean in brackets.

| Scenario | Confluo app | Other downloader | Result |
|---|---|---|---|
| No limit, 1 GiB | 1.70 (1.67 ± 0.07) | 6.36 (6.31 ± 0.26) | Confluo 3.7x faster |
| Server caps each connection at 1 MiB/s, 200 MiB | 7.32 (7.32 ± 0.02) | 7.48 (7.50 ± 0.04) | Confluo 2% faster |
| Server allows 4 connections, 200 MiB | 25.54 (25.50 ± 0.21) | 26.11 (26.10 ± 0.03) | Confluo 2% faster |
| Server without Range support, 200 MiB | 5.18 (5.19 ± 0.02) | 5.29 (5.30 ± 0.03) | Confluo 2% faster |
| 150 ms before each response, 4 MiB/s per connection, 200 MiB | 3.72 (3.63 ± 0.13) | 3.62 (3.63 ± 0.03) | no difference shown |
| One 20 MiB/s bottleneck, 200 MiB | 10.30 (10.30 ± 0.01) | 10.16 (10.14 ± 0.03) | **other 1.4% faster** |

The three server-limited rows were losses of 11%, 11% and 21% in the previous round (8.32, 29.3
and 4.48 s). What changed: the per-network speed meter no longer lags a tick behind, a clear gain
is accepted early, every lease worth splitting gets a new connection at once, and a refused
connection ceiling is tested again after one second instead of fifteen.

What is still not a win:

- **One shared bottleneck: the other downloader is 1.4% (0.14 s) faster**, consistently. Confluo spends about that
  long at the start finding out that 16 connections do no more than 8.
- **Slow first byte: no difference can be claimed.** The means are equal; Confluo's runs fall into two
  groups a quarter of a second apart (3.47 and 3.72 s) depending on which tick the tuner decides
  on, so its median is 3% worse and its best run 4% better.
- **One of the 7 Confluo-app runs with the 4-connection server did not finish within the harness's
  15 minutes** and is not in the numbers above (the other six and all seven CLI runs are). It did
  not happen again in 16 further runs. A cause was found that fits and was fixed: on Windows the
  saved list could not be replaced while another program had it open (the harness reads it every
  20 ms), and that failure was ignored, so a download could finish without "completed" ever being
  written. Replacing a file now retries for up to two seconds (`disk::replace_file`, with a test
  that holds the file open). Because the failure could not be reproduced, it cannot be shown that
  this was the cause.
- With `--rate-conn` the server sees up to 38 connections open for a moment although Confluo never
  runs more than 32: a connection whose tail was handed to another one is closed mid-response and
  the server notices a little later.

| Cost | Confluo engine (CLI) | Confluo app | Other downloader |
|---|---|---|---|
| CPU time per download (range over scenarios) | 0.1 - 1.7 s | 2.0 - 3.5 s | 12.8 - 60.1 s |
| Peak memory, whole process tree | 11 - 48 MiB | 358 - 395 MiB | 596 - 700 MiB |
| Requests for a 200 MiB file | 1 - 83 | same | about 200 |
| Installer | | 3.0 MiB | 258 MiB |
| Launch to ready (installed copy, 3 starts) | | 0.5 - 0.8 s | not measured the same way |

| Hard kill at 50% of a 200 MiB download, then relaunch | Confluo | Other downloader |
|---|---|---|
| File intact afterwards (3 of 3 runs) | yes | yes |
| Bytes fetched again | 6 - 16 MiB | 112 - 113 MiB |

**Soak (`bench/soak.py`).** A 1 GiB download at 40 MiB/s, interrupted 12 times at random moments
(11 hard kills of the downloader, 1 kill of the whole server with a restart seconds later): the
file had the SHA-256 of an undisturbed download and nothing was left behind. 223 MiB (22%) was
fetched twice, about 19 MiB per kill: what arrived since the last journal write half a second
earlier, plus what the server had already pushed into sockets.

**Desktop app under load.** Version 0.3.0, five minutes at 20 MiB/s with the lines running: memory of
the whole process tree stayed between 414 and 466 MiB (440 on average in the first minute, 463 in the
last), the page's JavaScript heap was 6 MiB with 57 DOM nodes at the end. CPU: the engine process about
4% of one core, the WebView processes together about 15% of one core (the lines drawing some thirty
frames a second and four data updates a second). Frame times were not measured.

Not measured, and therefore not claimed:

- **Real gain from two internet connections.** This machine has one uplink. With emulated links
  (`confluo get --emulate-links 4m,2m`), Confluo reached 83-95% of the sum of the links on a 60 MiB file.
  That shows the scheduler; it does not show two real networks. Nothing can make two interfaces
  behind the same router faster than one.
- Runs longer than five minutes, and files larger than 8 GiB.
- Public internet speed: one public mirror varied from 3.4 s to 11.9 s for the same file with
  plain `curl`, so it could not separate the tools. Files downloaded from it matched `curl` byte
  for byte.

## Tests

`cargo test --workspace`: 92 tests on Windows (a few fewer elsewhere: they cover Windows-only behaviour), plus one slow test run with
`--release -- --ignored` that downloads a 4.2 GiB file and compares every byte. The engine tests
run real downloads against the misbehaving server and compare every completed file byte for byte.
Covered: parallel ranges, servers without ranges or without a length, dropped and stalled
connections, refused connections and how fast the limit is found again, HTTP 429, per-connection
caps, speed limits, a complete server outage, pause and resume (including fourteen in two seconds),
a kill without warning, a file changing on the server, an expiring signed link, checksum mismatch,
mirrors (including a wrong one and one that never stops sending), a server answering ranges that end at the last possible byte, the same link downloaded twice at once, a file replaced on a server that names no version, a resume record held by another program, unequal routes, a dead route, a route removed mid-download, hostile
file names, eighteen downloads at once through the list, concurrent saves of the list, damaged and
hostile saved state, a file held open by another program, and the bridge refusing unpaired,
web-page, rebinding, forged, replayed and altered requests. Scheduler and range-set invariants are
property-tested.

Checked outside `cargo test`, by hand-run scripts in this round:

- **Browser extension in real browsers** (`extension/test/run.mjs`): Chromium 156 and Firefox 160
  with the unpacked extension and the real app. Ten steps each, all passing: the extension loads,
  finds the app, reports a wrong code, leaves the download to the browser while unpaired, pairs,
  hands the download over, the app completes it, and the browser does not also keep a copy.
  Branded Chrome and Edge were not driven (they no longer load unpacked extensions from the command
  line); they run the same Manifest V3 code as Chromium.
- **Installer**: silent install for the current user, start, a 300 MiB download through the
  installed copy with a matching SHA-256, the list surviving a restart, silent uninstall. After
  uninstalling, no program files, registry entry or Start Menu entry remained; the pairing code in
  the app-data folder is left on purpose.
- **Install command** (`site/install.ps1`): run for real against the page served locally; it
  installed and started the app, and refused an installer that had one byte appended.
- **Linux** (Ubuntu under WSL2, kernel 6.6): `cargo clippy -D warnings` clean, the test suite
  passed three times in a row, and the release `confluo` binary downloaded 500 MiB over 32 connections
  from the test server.

## Known gaps

- No torrents, Usenet, Telegram or FTP.
- DNS uses the system resolver unless two or more networks are in use on Windows, where each name is asked through the network the connection leaves through. Proxies follow the system (Windows settings and PAC scripts, the proxy variables elsewhere) or one you enter; a proxy on another computer is reached over the chosen network, one on this computer directly. A public name that the proxy itself resolves to a machine inside its network is the proxy's to refuse, as in a browser. Not measured: a proxy reached over a second real network, since the test PC has one.
- **macOS and Linux have only been checked by automated tests.** The engine builds and passes its
  tests on both in CI, and Linux was also run by hand under WSL2. Neither was tried on a machine
  with several real network interfaces, and the desktop app has only been built for Windows.
- The installer is not code-signed, so Windows SmartScreen will warn.
- The browser extension is not in any store; it is loaded unpacked.
- The resume journal is not authenticated. Someone who can already write to your download folder
  could mark bytes of a partial file as done. A checksum, when there is one, still catches it.
- The window may add a download to any ordinary folder (`..`, relative paths and `\\?\` or device
  paths are refused; network shares are allowed); a compromised window could pick one for you.
  The content-security policy allows the window no remote code, plugins, frames or form targets.
- A server that names no file version (no ETag, no Last-Modified) is checked by comparing a few
  samples of the bytes already on disk before a download resumes; a change elsewhere in a file of
  the same size is not seen without a checksum.
- A download task that panics would leave its row "running" until restart. None has been seen.
- Interface changes are pushed by the OS on Windows only; elsewhere they are polled each second.
- Completed-file hashing needs an expected checksum (given by you or advertised by the server).

## Licence

MIT. See `LICENSE` and `THIRD-PARTY.md`.
