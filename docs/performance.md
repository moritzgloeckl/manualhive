# Performance on small hardware

Manual Hive is meant to run on a Raspberry Pi 4 or 5 with 2 GB of RAM next to other
household services (idle memory under 150 MB, a lookup in under 10 seconds
at the 95th percentile). This page says how memory and lookup time are measured, what
the numbers are and where they come from. Every number can be reproduced with
`scripts/measure.sh` (see its header for all modes).

## Where they were measured

- **Machine:** a cloud container (Firecracker VM), 4 vCPUs of an Intel Xeon at
  2.3 GHz, 16 GB RAM, Linux 6.18, x86_64; release build, PDFium from
  `scripts/dev-setup.sh`, tesseract 5.3.4 with English, German and French.
- **Not a Raspberry Pi.** Memory numbers carry over closely (the same code, libraries
  and allocator settings; arm64 code is a little smaller), so the memory limits below
  hold on a Pi. Times do not: a Pi 4 is roughly 3–5 times slower per core than this
  machine and its SD card or USB disk is slower too, so expect imports and OCR to
  take several times longer there. Lookup times are server times over the loopback
  interface; the phone's network and drawing the page come on top. A real Pi 5 with
  a phone has not been measured yet.

## Memory

The resident set size (RSS) of the server process, from `/proc`: "peak" is the
kernel's high-water mark (`VmHWM`) while working, "idle" is after the work settled.
The plain run imports the end-to-end fixtures (four manuals, one scanned page, one
through the watch folder) with the background tasks running.

| Run (`scripts/measure.sh`) | Before tuning | After tuning |
|---|---|---|
| Plain: peak while importing / idle | 150.1 / 51.0 MiB | 68.2 / 44.8 MiB |
| `MEASURE_AI=1`: peak / idle with every AI feature on | about 146 / 52.5 MiB | 68.2 / 49.7 MiB |
| `MEASURE_MCP=1`: idle with MCP off / on | – | 44.7 / 47.6 MiB |
| `MEASURE_SLIM=1`: importing a 300-page manual and 30 MB and 90 MB scans | 154–159 MiB | 99.1 MiB |
| `MEASURE_SLIM=1`: making the three slim editions | 117–121 MiB | 108–112 MiB |
| `MEASURE_RECALL=1`: the recall check / idle before and after | 68.6 / 51.0 → 67.9 MiB | 54.0 / 45.6 → 50.3 MiB |
| `MEASURE_LARGE=1`: importing 3,000 pages (see below) | 177.5 MiB | 93.1 MiB |

What made the difference:

- **Page images for OCR** were the peak. An A4 page at 300 dpi went through a colour
  bitmap, two copies made while converting it and a grey image: about 100 MB for a
  9 MB result. PDFium now draws straight into one buffer of the final format (grey for
  OCR, RGB for thumbnails and pictures), so the page costs its own size and nothing
  more.
- **glibc malloc arenas.** By default glibc gives busy threads up to eight memory
  arenas per core; freed small blocks of short-lived work (parsed recall feeds, search
  and database work on blocking threads) stayed behind in them. Two arenas
  (`glibc.malloc.arena_max=2`, the same as `MALLOC_ARENA_MAX=2`) keep the peaks 5 to
  15 MiB lower and the memory held after a recall check at 5 MiB instead of 18 MiB.
  The binary sets it itself (it restarts once with `GLIBC_TUNABLES`, with a fixed
  mmap threshold); the Docker image and the systemd unit set the variable instead.
  Cost: imports about 5 % slower, lookups about the same.
- No concurrency default had to change for this: with two OCR workers the large
  import peaks at 93 MiB. On boards with less than 2 GiB the low-memory settings
  (one OCR run, one page render, one sanitiser of 256 MiB) lower it further.

## The large import (2 GB Pi profile)

`MEASURE_LARGE=1 scripts/measure.sh` writes a corpus of 20 manuals with 3,000 pages
(generated at run time: born-digital text in English, German and French with diagrams
and error-code tables, 60 scanned pages in four manuals that need OCR, two manuals with
an incompressible picture on every other page; about 70 MiB), starts the server in a
memory cgroup of 512 MiB without swap (the share of a 2 GB Pi budgeted for Manual Hive
and its OCR processes; the rest is the system, other services and the page cache),
sets the household languages to English, German and French and imports the corpus
through the API until every page is processed and searchable.

| | Before tuning | After tuning | After tuning, low-memory settings |
|---|---|---|---|
| Server peak RSS | 177.5 MiB (fails) | 93.1 MiB | 82.7 MiB |
| Server and tesseract together (cgroup, anonymous memory) | 200.8 MiB | 186.6 MiB of 512 MiB, no OOM kill | 102.3 MiB |
| Time until all 3,000 pages are searchable | 44 s | 42–43 s | 76 s |
| Idle afterwards | – | 55.0 MiB | 54.1 MiB |

"Low-memory settings" are `MANUALHIVE_INGEST_WORKERS=1`,
`MANUALHIVE_RENDER_CONCURRENCY=1` and `MANUALHIVE_SANITIZE_CHILDREN=1` (what the DietPi
installer writes below 2 GiB of RAM). Each tesseract run at 300 dpi takes about 45 MiB
of its own, which is why the cgroup total is about twice the server's peak with two
OCR workers. The run fails when the server's peak reaches 150 MiB or the cgroup kills a
process; on machines without a writable memory cgroup it says so and checks the
server's peak only.

## Lookup time

After the large import the same run makes 178 lookups the way the reader does: the
search, then the top hit's word boxes (for the highlight) and its thumbnail. The
queries are every model number (20), every error code printed on a scanned page (20),
every fourth other error code (118) and 20 phrases in the three languages. Times are
measured by the client (curl) over the loopback interface, so they include HTTP and
JSON but no real network.

| 178 lookups on 3,000 pages | p50 | p95 | max |
|---|---|---|---|
| Search alone | 17.7 ms | 24.1 ms | 36.3 ms |
| Search, word boxes and thumbnail | 57.5 ms | 67.2 ms | 77.6 ms |

All 138 error-code lookups found their page as the first hit, the 20 on scanned pages
(OCR) included. The run fails when the p95 of a whole lookup reaches 1 second
(`MEASURE_LOOKUP_P95_MS`) or a code is not found on its page first. The target
(10 seconds at the 95th percentile from sticker or search to the highlighted page, on
a phone against a Pi 5) adds the network, the phone opening the PDF and drawing the
page; that has not been measured end to end yet.

## Recommended settings

- **Docker, Unraid, Home Assistant:** nothing to set; the image carries
  `GLIBC_TUNABLES=glibc.malloc.mmap_threshold=1048576:glibc.malloc.arena_max=2`. A
  container memory limit of 1 GB (`--memory 1g`) leaves room for OCR and the web-page
  sanitiser; 512 MB is enough with the low-memory settings.
- **DietPi and Debian (systemd):** the unit sets the same variable, `MemoryHigh=640M`
  (the kernel reclaims and slows the service down above it) and `MemoryMax=1G`; below
  2 GiB of RAM the installer writes the low-memory settings.
- **Other glibc systems:** the binary restarts itself once with these tunables unless
  `GLIBC_TUNABLES` already sets them or `MANUALHIVE_MALLOC_TUNING=0`. On musl or other
  C libraries nothing happens and memory use may differ.
