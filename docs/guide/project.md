[← Documentation index](../README.md)

# About the project

How fast and small Manual Hive is, and how it is built.

## Performance

Measured with `scripts/measure.sh` on a 4-core x86 cloud container (not a Raspberry Pi:
memory carries over, times on a Pi 4/5 are several times longer); method and all
numbers in [docs/performance.md](../performance.md).

- **Memory:** idle about 45 MiB (50 MiB with every AI feature on). Importing 20
  manuals with 3,000 pages (60 of them scanned) peaks at 93 MiB in the server and
  187 MiB together with the two tesseract processes, inside a 512 MiB cgroup without
  swap; 83 and 102 MiB with the low-memory settings for boards under 2 GiB. The
  target is under 150 MiB for the server.
- **Lookup:** on those 3,000 pages, a search takes 18 ms at the median and 24 ms at the
  95th percentile; search plus the highlight's word boxes and the page thumbnail
  58 ms and 67 ms. All 138 error codes looked up (20 of them on scanned pages) were
  found on their page first.
- **Import speed:** the 3,000 pages are searchable after about 42 seconds on that
  machine with the default two OCR workers (76 seconds with one); OCR dominates, so a
  Pi needs minutes for the same.
- **Settings:** the binary, the Docker image and the systemd unit use two glibc malloc
  arenas and a fixed mmap threshold (`GLIBC_TUNABLES`, see `manualhive --help`); the
  systemd unit caps the service at `MemoryMax=1G`.

## How this project is built

Manual Hive's code, tests and documentation are written largely by AI agents (Claude),
and AI agents also did the code and security reviews. The maintainer sets the goals,
makes the product decisions and decides what is merged and released. There has been no
independent human security audit. Every change goes through the same gates as any other
contribution (formatting, lints, unit, integration and browser tests, license and
advisory checks).

| Document | What's in it |
|---|---|
| [docs/adr/0002-license-policy.md](../adr/0002-license-policy.md) | License and dependency policy (no GPL/AGPL dependencies) |
| [docs/performance.md](../performance.md) | Memory and lookup times on small hardware, method and numbers |
| [CONTRIBUTING.md](../../CONTRIBUTING.md) | How to contribute, DCO sign-off |
| [SECURITY.md](../../SECURITY.md) | Reporting vulnerabilities, security model |
| [CHANGELOG.md](../../CHANGELOG.md) | Changes by version |
