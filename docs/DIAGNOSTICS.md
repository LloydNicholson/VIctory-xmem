# Diagnostics and development

[Back to README](../README.md)

Build the diagnostics profile with:

```sh
PROFILE=diag ./build.sh
```

| Setting | Effect |
|---|---|
| `VICTORY_PAGE_SAMPLE=1`, `VICTORY_LOOP_PROBE=<shader hash prefix>` | Samples pages visited by a selected BVH traversal shader (diagnostics build) |
| `VICTORY_RT_STAMPS=1` | GPU dispatch timings for comparing runs (diagnostics build) |
| `VICTORY_RECORD`, `VICTORY_RECORD_FRAMES` | Diagnostics capture |
| `VICTORY_SHADER_OPT=63` or `191` | `63`: default shader optimization passes. `191`: adds the experimental pass |
| `VICTORY_NATIVE_GRAPHICS=1` | Native pipeline variants |
| `VICTORY_FIDELITYFX_FRAMEGEN_DEBUG=7` | Frame-generation overlay bits, summed: 1 tear lines, 2 reset indicators, 4 debug view, 16 pacing lines (proxy only) |

### Performance analysis

```sh
tools/session-fps.sh [log] [min-draws]
```

Replace or omit the bracketed arguments. The tool summarizes in-world
`stats: frame` samples: average, median, min, max, preparation time and copy
time.

- Compare runs with fixed paging settings, at the same save, output size and
  refresh rate.
- The residency log gives the last pass duration and the number of pages demoted
  after a CPU access within two seconds of promotion.
- BVH page samples locate shader accesses and report residency at readback.
- Present timing reports successful render presents, generated frames and
  optional display timestamps. One timestamp sample can cover several display
  presents.
- At 60 Hz with one generated frame per rendered frame, the target render
  interval is about 33.3 ms.
- With `VICTORY_FIDELITYFX_FRAMEGEN_DIRECT=1`, the `stats: fg_direct` log line
  counts presents and shows where real frames landed.

### Native graphics and shader passes

With `VICTORY_NATIVE_GRAPHICS=1`, native `0x1c8` pipelines cache variants by
target format, depth, sample count and topology. The NGG translator accepts
fixed procedural triangles with 3 vertices, 1 primitive and connectivity 0,1,2.

Shader cache keys include `VICTORY_SHADER_OPT`. When comparing `63` with `191`,
use the same capture with warm pipelines and check both the image and the GPU
frame time.

### Compare an Xbox frame with a VIctory recording

Compare a completed `VICTORY_RECORD` capture with Xbox frame PNGs:

```sh
victory replay compare-xbox capture-1 xbox-frames --out comparison
```

- Match game build, scene, camera, output dimensions, SDR color space and frame
  order.
- Supply one opaque 8-bit RGB PNG per recorded present, or a directory with
  `frame-1.png` to `frame-N.png`.
- **The report directory must be new.** Open `comparison/index.html` to see each
  Xbox reference, recorded VIctory image and difference mask.
- By default any RGB difference counts. `--threshold 3` highlights pixels where
  any channel differs by more than 3.
- The replay traces up to six regional peak differences per frame. Click an image
  for coordinates, or probe exact pixels on a new run with
  `--pixel 640,360 --pixel 900,500`.
- Probes observe the presented texture and show the last observed change. Use
  `replay --pixel` to follow a final copy back to an intermediate texture.
  Writes of identical values are not observable.
- Image comparison works from the PNGs even when GPU replay is unavailable.
