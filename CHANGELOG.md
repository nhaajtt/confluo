# Changelog

## Unreleased

Hand over
- One file from this PC to another PC that runs Confluo, over the networks they share: `confluo send <file>` gives a code, `confluo receive` asks for it (so it stays out of the history of the terminal; scripts can give it as an argument), and the window has "Hand over" with the same two sides. The receiver sees the name and size and says yes or no before anything is saved. Nothing listens until a code is made, only on the networks ticked (private addresses of real network cards by default; public, VPN and virtual ones are left unticked with the reason), TLS 1.3 with `X25519MLKEM768` only, a proof of the secret inside the connection, one receiver, 15 minutes to begin (a running transfer is not cut off by that), every piece hashed and checked before it is written, a file is whole only when the disk has every piece.
- The window shows it in English and Vietnamese (the language of the system chooses; what a failed receive, a warning about a name and the reasons a network is not ticked say is in both). Looked at in a test window of its own with a half-size picture of each state: choosing, a code with its time left and Stop, progress, the question with Save it and No, done and failed, in both languages and at the narrowest size.
- Windows' reading of a network as public, private or a company's is read (never changed) and the sender is told when a network it listens on is public, because Windows then usually keeps the other PC out.
- The PC is kept awake while bytes move (a download or a hand over) and for one minute after the last one, then let go (Windows only; the screen may still turn off).
- Measured on this PC, 127.0.0.x only (link emulation, 5 runs): 64 MiB over 4 and 2 MiB/s links took 11.1 to 11.5 s, 92 to 96 % of the sum (the aim was 85 %; before: 12.6 to 13.2 s, 80 to 83 %). A connection now asks for as many pieces ahead as its speed brings in half a second, and a connection with nothing left asks again for what a much slower one still holds, the first whole copy being the one written; the fast link cut at 6 s: done, byte exact, 1.07 times what the slow link needs for the rest; both cut at 6 s: an error within 10 s of the cut. 2 GiB with no limit on loopback: 637 to 950 MiB/s when the disk is quiet, 100 to 250 MiB/s when it is busy (the aim was above 1 GiB/s, not reached; writing and flushing 1 GiB alone took 450 to 1,180 MiB/s on this PC, reading 4,000 and more, hashing 5,600 and more, TLS on one connection 240 to 640). A file of 4 GiB and 37 MiB (sparse) with bigger pieces starts, ends and resumes after the sender went away in the middle: 63 s. A disk that wakes up 12 s late is waited for. With seven receivers that read nothing the sender held 7 MiB and its memory grew by 10 MiB.
- The command-line program is 9,417,216 bytes (before Hand over: 8,873,984).

Faults fixed after the review of this release
- A proxy that is there but cannot be used (SOCKS, an HTTPS proxy, a scheme Confluo does not know), from the environment, Windows or a PAC script, no longer means "no proxy": nothing goes direct, and the download stops with one sentence naming the kind of proxy and where it was found.
- A second link that serves a different file can no longer finish the first link's file unseen. With a checksum of the whole file the second link goes on and the check at the end decides. Without one, a download with less than 64 MiB done starts again from zero on the other link and says so; with more done it keeps trying the first link, says that another link is ready, and the window shows "Start again from the other link" (the command line: `--restart-on-other-link`).
- A receiver that went silent (its PC lost power) no longer blocks the same person for the 15 minutes: a receiver that proves the secret takes over a claim that has not been accepted; after the yes nothing changes. Every accepted connection has keep-alive.
- A name that hides a program behind a harmless ending (`invoice.pdf.lnk`, `photo.jpg.exe`) is a warning of its own with the real ending spelled out, before the yes of a hand over and after it; more program endings and labels are known. A file that could not be looked into is said so, and is not called clean.
- The free space of a folder that does not exist yet is that of the nearest folder that does. A network Windows calls public is not ticked by default. A wrong piece in a hand over keeps the pieces that were checked. The sender says "done" after the receiver has put the file in place. A code can name only addresses a sender would offer (loopback only in tests and with `CONFLUO_HAND_LOOPBACK`). The browser bridge signs a ping and an offer with different prefixes, and an offer seen once is not taken again within its 120 seconds. A login, a cookie or a password no longer appears when a download's settings are printed with `{:?}`.
- CI: the Linux and macOS jobs failed on a helper that only a Windows test used, and the fuzz job failed building `cargo-fuzz` with the nightly compiler; both are mended and the local check now also builds and lints the Linux target.

Faults fixed
- A queue to a slow disk was counted in 64 slots, so with 16 MiB pieces up to a gigabyte could wait in memory. It is counted in bytes now, at most 64 MiB (a bigger piece goes alone), for downloads and Hand over. With 80 pieces of 16 MiB and a disk that takes 25 ms more for each write: 1,063 MiB of memory before, 88 MiB after. A 1 GiB download on loopback: 703 to 862 MiB/s before, 700 to 917 MiB/s after.
- The tests of the file type model took more than 15 minutes in a debug build (the run was ended at that limit); the engine is optimised in debug builds now and they take 20 seconds.

Is it what it says?
- A finished file that is a program behind the name of a picture, a document, an archive or a film (`invoice.pdf` that is a Windows program) is named in one sentence under the file, and "Show in folder" asks once before it goes on. It is not a verdict on harm, archives are not unpacked and nothing is run. 0 false alarms on 20,539 ordinary files (541 of them with a name that could speak); 135 of 189 made-up mislabelled files found. The file type model (Magika, 3.1 MB of numbers) is part of the program, run by about 200 lines of its own arithmetic instead of a general model runtime, and loaded only for such files; the program is 3.2 MB larger (5,632,000 to 8,873,984 bytes for the command-line program), and it gives the same results as before (0 false alarms in 20,539 files, 135 of 189 finds).
- The sentence about a file that is not what its name says is shown in the accent colour, and "Show in folder" then asks "Opening it could run it." with "Show it anyway" and "Leave it" as buttons you can reach with the keyboard: focus goes to "Leave it", and returns to "Show in folder" afterwards. The sentence about a look-alike address now also spells the address out in plain letters (`xn--...`), because the two otherwise look the same.
- An address written with letters of other alphabets to read like a well-known name is named under the finished file; honest names in any alphabet are left alone.

Proof of what you got
- Under a finished file: what was shown about it and by whom (a checksum you entered, a hash a store or the same server lists, a Metalink), and what could not be checked. Lookups go only to the link's host or the store's own API, carry nothing of the link, and can be switched off. Metalink piece hashes repair bad pieces and name the address that sent them.
- The sentence about how the connections were encrypted counts only connections that brought bytes of the file, and survives a pause or restart; for a part fetched by a version that kept no tally it says that it is not known.
- A file that matches a checksum you entered, the server's own digest or a listed hash for the whole file is not taken apart by piece. Repair gives up after three pieces in a row that no source can deliver, and treats a piece list that disagrees with more than half of the pieces as out of date. Pause and cancel work while pieces are checked.
- A store's own digest (GitHub, PyPI, npm, Hugging Face) that does not match the file is a failure, like your own checksum, after the store is asked once more. A store that refuses the question (GitHub's hourly allowance used up, for instance) is shown as "Not checked", never as "Nothing to check it against".
- When the bytes came from another server than the one that lists the hash (a distribution's redirector and its mirrors), the sentence names both. Lists are asked for once per folder, not once per file, and stop being asked for in a folder after three files without one.
- Links to `releases/latest/download/` on GitHub and to Hugging Face repositories without an owner are understood; an npm hash that is only SHA-1 is called a weak hash.
- Who made it, said as exactly as it was shown: "Signed by <name>, as Windows checked it" for a Windows program (Windows' own check, no window, 25 seconds at most, never run); "Built by the repository owner/name on GitHub" or "Published as a release of the repository owner/name" from a Sigstore bundle beside the file or GitHub's list of attestations, only when it names the repository the link names; "Signed with the key you entered" for a `.minisig` beside the file, checked with a minisign key you gave (`--minisign-key`, or one kept for a site in Setup). Changed bytes are a plain warning; what cannot be checked now says why ("Not checked: ..."); no signature is normal. Two Sigstore roots are carried and checked by hash; nothing is fetched to renew them.

- The file is marked "from the Internet" before it has its final name and counts as finished once it is in place: a stop while the signer check still runs is a finished file on the next start, never a second download or "name (1)". The row says "Checking who made the file". The time Windows gets grows with the size of the file (one more second per 50 MiB) and the file stays free to move, rename or open meanwhile.
- Wording: a signature Windows refuses is a plain warning; a name in a certificate no authority Windows trusts stands behind is "names itself", never "signed by"; only a build provenance is "Built by" (other statements are "Attested by a workflow", a bare signature "Signed by a workflow"); a release record names its tag and a link to another tag gets no proof; a store's own digest that does not match says whose it was.
- minisign: with a key the signature file is always asked for; a signature that does not hold for a key you gave keeps the file as `<name>.does-not-match`, checked before the file gets its name; lookups off and a key given says so.

- Each network speaks for itself: with two or more networks in use on Windows, a name is asked of Windows through the network a connection leaves through, so encrypted DNS, a VPN's resolver and the policy table are obeyed and Confluo sends no DNS question of its own. Anything that is not a clean answer, a slow network included, goes to the system resolver at once; a network is left alone only after three silences in a row. With one network nothing changes. Setup has a switch; off is exactly the earlier behaviour. A server's Encrypted ClientHello keys, from its HTTPS record, hide the name of the site inside the handshake, with a plain retry if that fails. The gain in time was not measured (the test PC has one network).
- A Windows build that hands over a site's HTTPS record in its parsed form instead of as it came on the wire is understood too; whatever cannot be read with certainty means no Encrypted ClientHello keys, never a wrong key list. A network that does not answer can keep only a few questions waiting inside Windows at once; the rest go to the system resolver straight away.

Faults fixed
- HTTPS trusts what the system trusts (the platform verifier, so company scanners and private authorities work once the PC trusts them) and says "This connection is read by <name>" when a non-public authority vouches for it.
- Proxies: Windows settings and PAC scripts, the proxy variables elsewhere, or one entered by hand; `https` goes through a CONNECT tunnel, a password is stored sealed, `--proxy` and `--no-proxy` in the command line.
- Metered, mobile-data and roaming networks are left out of automatic mode until you let one in, remembered per network. A sign-in page of a captive portal is never saved as the file.
- Links with `user:password@` or a signed query are sealed in the saved list and shown with the secret hidden; older lists are converted.
- A file that fails its checksum is kept as `<name>.does-not-match` with a "Fetch again" button instead of being deleted. Only `Repr-Digest` and `X-Checksum-Sha256` are believed as server digests.
- A mirror is mixed in only when it shows the same strong digest; a look-alike is a spare, used when the main links keep failing.
- Hashing runs while the file downloads: after the last byte of a 2 GB file the checksum takes about 0.1 s instead of 1.1 s.
- One connection budget per gateway; the link to the browser keeps trying when its port is taken; one unreadable row no longer loses the whole list; two downloads naming the same file no longer replace each other.
- UTF-8 in `Content-Disposition` and `Location`, `filename="a;b.zip"`, and a `Retry-After` date are read correctly.
- Through a proxy a public site still cannot send a download to a machine nearby: the address a redirect names is judged itself (literal addresses in every spelling, IPv4-mapped IPv6, `localhost`, single names such as `nas`, `.local`, `.lan`, `.home.arpa`, `.internal`). A proxy script is told only the host, never the path or a login in the link. A proxy address that cannot be used stops downloads with the reason instead of going around it. A proxy script that never answers no longer holds a download for ever. The proxy's login is never replaced by a header from outside, and the link's own password never reaches a proxy.
- "This connection is read by ..." is shown only when Windows says the root was added to this PC, never for a public authority (checked against Microsoft's own list); on other systems nothing is claimed.
- Each link answers for itself: a first link inside your network no longer lets a public mirror beside it send the download inside. A login in a link that sits inside another link, and a key after `#`, are masked and sealed too.
- A finished download that another program (a virus scanner, an indexer) still holds open is waited for, up to ten seconds. Before, Windows' "in use" answer ended it at once with a disk error.
- A file that needs more than 4 GiB on a FAT32 drive is refused up front with the reason; a drive that fills during a download fails with a plain error.
- Fuzz targets for every parser of outside data (`fuzz/`), the same entry points run as property tests in the normal test run; one overflow on a list with the largest possible id was found and fixed.

## 0.3.0

A new window
- The whole window is the download: every network enters from the left as a band of lines, they join, and
  run on into the files on the right. A band is as wide as its share of the speed, and a file fills exactly
  where its data is being written, in the colour of the network that brought it.
- Click a network to cut it off or let it back in, even in the middle of a download. The slider under it
  limits how fast it may go.
- Click a file to open it where it stands: what holds the speed back, the last minute, what each network brought.
  Once it is here, its bar stays divided by how much each network carried.
- One field takes links, several links at once, mirrors, and a few words such as `pause all` or `limit 2m`.
- When a server refuses a link, the window says why in plain words.
- The choice of accent colour is gone. Dark and light stay.

## 0.2.1

- Downloads over HTTPS agree on their keys in a way that also resists a future quantum computer, with every
  server that offers it.
- Every library is up to date; this closes three reports against serde_json and one against cookie.

## 0.2.0

One command installs everything
- The installer carries the command line: `confluo` opens the app from a terminal, `confluo get <link>`
  downloads without the window. The app's folder goes on your PATH, and off it when you uninstall.

New app icon
- The app, extension and site icon is now an element tile: "Co", Confluo, number 16, on orange.

Safety
- Finished files carry the Mark of the Web, so Windows checks them like browser downloads.
- A redirect from a public site to a local address is refused by the address the connection really
  reaches, so a name that resolves to a private address no longer slips through. IPv4-mapped IPv6,
  shared (100.64/10) and "this network" (0.0.0.0/8) addresses count as local. Links that point at a
  machine nearby may still be redirected within the local network.
- Proxy-Authorization, like Cookie and Authorization, goes only to the site of the link.
- The resume journal names links by a digest; signed links and passwords no longer sit in the
  download folder. Journals from 0.1 are still recognised.
- Download folders must be ordinary full paths (no `..`, no device paths); network shares still work.
- The bridge drops a caller that stops sending halfway (408) after ten seconds.
- Superscript COM/LPT and CONIN$/CONOUT$ are treated as reserved file names.
- The window's content policy also forbids plugins, frames, `<base>` and form targets.

Fixes
- A server answering a range that ends at the last possible byte no longer makes a download ask for
  the same bytes for ever.
- Probe answers and mirror samples are no longer read whole, however long they are.
- Two downloads of the same link into the same folder at once each get their own file.
- Resuming from a server that names no file version checks the bytes already on disk first; a file
  replaced on the server is fetched again instead of being mixed with the old one.
- A resume record that cannot be written for a while (a virus scanner holding it) no longer ends the
  download.
- A disk error is reported with its real cause to everyone who asks.
- Pausing a download that is being removed no longer keeps its partial file; removing a download
  that never started no longer deletes another download's partial file of the same name.
- In the window, a late update no longer brings back a removed row, and a failed network poll keeps
  the last answer.

Speed
- With the default even split, the answer to the probe is used as the first data stream again
  instead of being thrown away; a slow server answers a few hundred milliseconds sooner.

Accessibility
- Setup: Tab stays inside the drawer, focus returns to the Setup button on close, arrow keys move
  between options, and network switches are named.

Inside
- `download.rs` became a module; the window's parts got their own files.
- `scripts/check.sh` runs every check; CI uses it.

## 0.1.0

First release.
