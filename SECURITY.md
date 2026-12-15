# Security

## Reporting a vulnerability

Report it privately through GitHub:
https://github.com/whit3rabbit/pirateface-rs/security/advisories/new

Please don't open a public issue for a vulnerability. Include the version (`pf --version`), what you
ran, and what happened.

## Supported versions

Only the latest published version gets fixes.

## What counts

This crate handles untrusted input from the network (site answers, .torrent files, magnets, swarm and
web-seed data, magnet-index shards) and writes to your disk. Examples of what to report:

- A file written outside its destination folder, or a local file changed or deleted.
- Downloaded bytes placed without matching their expected hash.
- The Hugging Face token or the Pirate Face key sent to any host other than the one it belongs to.
- A crash, hang or memory blowup caused by remote input.
- A way to make `pf` seed or submit a gated or private model.

Problems with the Pirate Face site itself belong to the Pirate Face project (https://pirateface.co),
and bugs in the Python client to https://github.com/pirateface/pirateface_cli.

The rules the code is built to keep are listed under "Security invariants" in [AGENTS.md](AGENTS.md).
