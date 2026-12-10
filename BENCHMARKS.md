grab-site 4 (Rust) vs grab-site 3 (Python + wpull)
===

Both versions crawled the same local site, served by `examples/bench_site.rs`:
deterministic HTML pages, each linking to ten other pages, one stylesheet, one
script and one of 200 images. The machine had 4 cores. Both used default options
(concurrency 2, dupespotter on, the `global` ignore set) unless noted. The
dashboard port pointed at a closed port, so neither spent time on a dashboard.
Times come from `wait4(2)` and are the median of 2-3 runs.

grab-site 3 was installed from this repository's last Python commit: grab-site
3.0.0 with wpull 5.1.0 on Python 3.12.

### 5,000-page site (5,207 fetches)

| | grab-site 3 | grab-site 4 | |
|---|---:|---:|---|
| Wall time, concurrency 2 | 50.2 s | 1.73 s | **29× faster** |
| Wall time, concurrency 8 | 50.7 s | 1.19 s | **43× faster** |
| CPU time (user + sys) | 50.1 s | 3.0 s | **17× less** |
| Peak memory (RSS) | 104 MB | 44 MB | **2.4× less** |
| Pages/s, concurrency 8 | ~103 | ~4,380 | |
| WARC size | 8.35 MB | 7.42 MB | 11% smaller |

grab-site 3 is CPU-bound: its wall time equals its CPU time, so raising
`--concurrency` does not help it. grab-site 4 uses several cores and is limited
by fetch latency, so more concurrency still helps.

### 50,000-page site (50,207 fetches)

| | grab-site 3 | grab-site 4 | |
|---|---:|---:|---|
| Wall time | 470 s (7 min 50 s) | 15.9 s | **30× faster** |
| CPU time | 464 s | 28.1 s | **16× less** |
| Peak memory (RSS) | 108 MB | 52 MB | **2.1× less** |

Both crawled all 50,205 URLs. Both keep their queue on disk, so memory grows
slowly with the size of a crawl: grab-site 4 went from 44 MB to 52 MB.

### Same results

On the 5,000-page site, both versions:

* queued the same URLs. `gs-dump-urls` gave identical sorted lists for `done`
  (5,205), `skipped` (2: `robots.txt` and `sitemap.xml`), `todo` and `error`.
* wrote the same records: 1 warcinfo, 5,207 requests and 5,207 responses.
* produced WARCs that pass `warcio check`, which verifies every payload and
  block digest.

### Startup and install

| | grab-site 3 | grab-site 4 |
|---|---:|---:|
| `grab-site --help` | 66 ms | 1.8 ms |
| `gs-dump-urls DIR/wpull.db done` (5,205 URLs) | 51 ms | 2.5 ms |
| Install size | 119 MB virtualenv (Python, lxml, wpull, autobahn, re2, ...) | 20 MB, three binaries (7.7 MB as `.tar.gz`) |
| Runtime dependencies | Python 3, libxml2/libxslt, a C++ toolchain for re2 on some platforms | libc |

Installing grab-site 3 also needed workarounds in 2026. Its wpull dependency
pulls `yapsy` from a GitHub archive URL, and the PyPI release of yapsy imports
`distutils` and `imp`, which Python 3.12 removed. wpull also crashes at startup
on an `http_proxy` value without a port.

### Reproducing

```
cargo build --release --examples
target/release/examples/bench_site 18500 5000 &
GRAB_SITE_PORT=1 target/release/grab-site --dir bench http://127.0.0.1:18500/
```
