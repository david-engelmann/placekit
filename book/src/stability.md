# API Stability Policy (`v1.0.0`)

Starting at `v1.0.0`, public symbols across `placekit` (Python) and `placekit-core` (Rust) follow strict Semantic Versioning:

- Breaking changes occur only in `2.0.0+` major releases and carry explicit `CHANGELOG.md` migration notes.
- `from_api` model decoders and `placekit.testing` fixtures remain backwards-compatible across minor releases.
- `abi3` (`cp310+`) wheels build cleanly for Linux (`manylinux_2_28` x86_64/aarch64), macOS (x86_64/arm64), and Windows (x64) with `SHA256SUMS.txt` and SLSA Build Provenance v1 attestations.
- Security audits (`cargo audit`, `cargo deny check`) run with zero ignored advisories.

Full contract: [docs/STABILITY.md](https://github.com/david-engelmann/placekit/blob/main/docs/STABILITY.md).
