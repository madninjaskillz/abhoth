# Layouts v2: VRAM caps per engine (survey)

Read-only survey for [LAYOUTS-V2.md](LAYOUTS-V2.md) §3 ("each role may declare `vram_gib`; the engine is
started with a matching cap"). Taken on DeepThought on 2026-12-20 around 13:00. Nothing was started, stopped or
changed. Sources: the router config `/mnt/Storage/ai/router/cutover/router.onedocker.toml`, the engine sources
on DeepThought, `nvidia-smi`, Prometheus (`nvidia_smi_memory_used_bytes`, history from 2026-12-16 on), and the
trial notes (`vx-build/TRIAL.md`, `sfnx-build/TRIAL.md`, `jeveration-build/TRIAL.md`).

## 0. Cards and what is on them now

| Card | GPU (nvidia-smi index) | Size | In use now | What |
|---|---|---|---|---|
| A | V100-SXM3-32GB (1) | 32 GiB | 19,494 MiB | `vxd-a` (Muse Glimmer 1.5 30B, VXD trial) |
| B | V100-PCIe-32GB (0) | 32 GiB | 19,494 MiB | `vxd-b` (same) |
| C | V100-SXM2-16GB (3) | 16 GiB | 12,204 MiB | `whisper-acft-c` 1,018 MiB + `comfyui-c-c` 11,186 MiB (Qwen-Image 2.1 Q4 resident, idle) |
| D | Quadro M4000 (2) | 8 GiB | 5,858 MiB | `kokoro-d` 2,322 MiB + `jarvis-tts-d` (Chatterbox nano) 3,536 MiB |
| DT-CPU | EPYC | — | — | sa3, whisper-fw, whisper-http, jeveration-cpu (no GPU) |

The TOML calls the 16 GB V100 **C** and the M4000 **D** (the nvidia-smi index order is the other way round).
All cards are in compute mode Default; MPS is not in use, so every process gets its own CUDA context and there
is no driver-level memory limit per process.

Recent history (Prometheus): A/B ran sFNX Swift (one server over A+B) at 24.4 / 25.8 GB until 2026-12-19 23:40;
card C peaked at 14.8 GB on 2026-12-20 (Jeveration GPU trial 13.8 + whisper 1.0) and at 12.2 GB with ComfyUI.

## 1. Summary table

"Cap kind" uses four words throughout:

- **hard**: the process cannot allocate past the number (an allocator limit); the engine OOMs itself instead of
  its neighbour.
- **fixed-at-start**: the engine sizes everything once at start (weights, KV pool, buffers) and then stays flat;
  the size is set by flags, so it is predictable, but nothing stops a later allocation (CUDA context, cuBLAS
  workspace, graphs) from adding a little.
- **fills-free**: at start (or continuously) the engine takes whatever free VRAM it sees, less a headroom. Safe
  only if it starts last, or if a flag turns the "fill" into a fixed number.
- **soft**: a planning hint; the engine tries to stay under it but peaks (activations, VAE decode, caching
  allocator) can go over.

| Engine | Model we use | Cap mechanism | Cap kind | Fixed overhead | Measured now | Minimum for our model |
|---|---|---|---|---|---|---|
| **ninfer** (`ninfer-merged`, build all-025), Qwen4 / Swift (`qwen4_exp`) | Swift Qwen4 35B-A3B Q8_0, 1 lane, 256k | `--expert-cache-mib N` (caps the VRAM expert cache and **turns off** the elastic monitor); `--vram-headroom-mib N` (what the cache leaves free); `--kv-capacity` fixed (262144 in the profile) | Default: **fills-free and elastic** (grows into free VRAM after 30 s, shrinks only when free < headroom/2). With `--expert-cache-mib`: **fixed-at-start** | ~0.4 GiB context + graphs reserve (`internal_reserve`) | not running (no Prometheus history; by the code it takes the card less 256 MiB) | non-expert weights + KV (256k int8) + graphs ≈ 4 GiB (`profile vram_gib = 4.0`) plus as much expert cache as you give it; runs with a small cache (more misses from pinned RAM, slower) |
| **ninfer** dense / Inkling (`kv-capacity auto`) | Inkling 2 Mini Q8, 4 lanes | `--kv-capacity N` (fixed pool) instead of `auto`; `--fit-context MIN` + `--vram-headroom-mib` on Qwen3.8 dense | `auto` = **fills-free** at start (free − 1 GiB); with a number: **fixed-at-start** | ~0.4 GiB | not running | artifact (~19 GiB for Inkling Q8) + profile 7 GiB per the TOML |
| **vxd** (VoltaXceed-Dense) | Muse Glimmer 1.5 30B VTQ_T4 + DFlash-2 + vision, 128k INT8 KV | None as such. Size follows `--ctx` (KV), `--drafter-mib`, `--vision-mode vram\|hybrid\|stream` and `--vision-vram-layers N`. The planner budget is `min(total − margin, free − margin)` at start; if the text weights do not fit it **offloads layers to RAM** instead of failing | **fills-free at start** for the optional parts (vision auto tier, `w_full_f16` scratch), otherwise **fixed-at-start** | ~0.4 GiB | **19,494 MiB** on A and on B | README: 14.9 GiB at 32k ctx without vision; ours 18.8 GB at 72k, 19.0 GiB at 128k with vision in VRAM |
| **sFNX** (trial) | Swift Q8_0 over A+B, 4 lanes, 256k | env: `FNX_ARENA_RESERVE_MIB` (default 512), `FNX_KV_RESERVE_MIB` (default 1024), `FNX_ARENA_BASE_PAGES` (fixes the pool), `FNX_EXPERT_RAM_GIB` (+ `FNX_EXPERT_PROFILE`, moves the coldest experts to RAM), `FNX_ARENA=0` | **fixed-at-start**, sized from free VRAM (a short card puts more experts in RAM and says `fnx: VRAM short by N MiB`); the arena lends expert slots to K/V **inside** its own allocation, so it does not grow later | ~0.4 GiB per card | not running; last run 24.4 / 25.8 GB with 6.7 / 8.1 GiB free beside it | spans **two cards**; ~24-26 GB a card with every expert in VRAM; less with `FNX_EXPERT_RAM_GIB` |
| **strata** | Qwen3.8 Flash-Next IQ3_S | `--expert-cache auto\|N` (N = number of largest expert blobs, not bytes); `--kv-resident`, `--kv int8`, KV in pinned RAM | `auto` = **fills-free** at start; with N: **fixed-at-start** | ~0.4 GiB | not running (qfn-llm compose app; no container exists) | profile 4-6 GiB + expert cache; retired from layouts (Flash-Next skipped) |
| **llamacpp** | Inkling / Qwen4 GGUF | `--fit on` (set in defaults) sizes to free VRAM with a margin; fixed `--ctx-size`, `--cache-type-*`, `-ngl`, `--ubatch-size` | `fit on` = **fills-free** at start; without it **fixed-at-start** (KV + compute buffer allocated up front) | ~0.4 GiB | not running | per TOML profiles: artifact + 6-11 GiB |
| **ComfyUI** (`comfyui-c-c`, legacy ModelPatcher: torch 2.7.1 < 2.8, so DynamicVRAM is off) | Qwen-Image 2.1 Q4 (6.0 GB diffusion + 4.2 GB text encoder + 0.6 GB VAE); LTX-Video 2B | `--reserve-vram X` (now 1.5): headroom it keeps **beyond the device's free memory**, which already counts other processes. `--vram-headroom` only applies with DynamicVRAM (torch ≥ 2.8). `--lowvram/--novram/--disable-smart-memory/--cache-none` shrink use. No flag caps the total | **soft**: it plans each model load against free VRAM (partial loads when short) and keeps models resident afterwards (smart memory), so it **fills free VRAM over time**; activations and VAE decode can overshoot | ~0.5 GiB (torch + cuBLAS + cudaMallocAsync pool) | **11,186 MiB** idle with Qwen-Image resident; peak ≈ 13.8 GiB (Prometheus, card C 14.8 GB incl. whisper) | Qwen-Image ≈ 7.5 GiB with text encoder unloaded between steps (slower); 11-12 GiB to keep everything resident; the 2026-11 note said "Qwen peaks ~7.2 GB" |
| **Jeveration** (GPU trial, `jeveration-c`, exited) | Jeveration 512 px (Qwen3.5-4B + LoRA) | env `JEV_MEM_FRACTION` → `torch.cuda.set_per_process_memory_fraction(f, 0)`, plus `empty_cache()` after every request | **hard for PyTorch allocations** (the fraction is of the whole card, not of the free memory); the CUDA context and cuDNN/cuBLAS handles sit outside it | ~0.4-0.5 GiB outside the fraction | not running; trial: 13.8 GB idle, peak 13.7 GiB allocated / 13.9 GiB reserved at 0.90 | ~13.9 GiB (one decoder on the GPU at a time); does not fit beside ComfyUI on C |
| **jeveration-cpu** | same, fp32 | CPU only | n/a | 0 | 0 | 0 VRAM |
| **whisper-acft** (`whisper-acft-c`, torch 2.6) | acft-whisper-small.en fp16 | none (server calls `empty_cache()`); no fraction env. Could take `PYTORCH`-side `set_per_process_memory_fraction` if added to `server.py` | **none** (small and steady in practice) | most of its use: weights ≈ 0.5 GB, the rest is context + cuBLAS | **1,018 MiB** steady | ~1.0 GiB |
| **Chatterbox** (`jarvis-tts-d`, nano, torch 2.6) | Chatterbox nano + jarvis voice | none (no fraction, no `empty_cache`; `CBS_DEVICE`) | **none**; the caching allocator keeps its peak | ~0.4 GiB | **3,536 MiB** | ~3.5 GiB (TOML `memory_gib = 3.5`) |
| **kokoro** (`kokoro-d`, torch 2.6) | Kokoro-82M | none | **none**; allocator cache holds ~2 GiB for an 82M model | ~0.4 GiB | **2,322 MiB** | weights 0.2 GB; ~1 GiB would do with a fraction + `empty_cache` |
| **sa3** (Stable Audio 3) | SA3 medium, LiteRT/TFLite | CPU only (`NVIDIA_VISIBLE_DEVICES=void`); RAM guard `SA3_MIN_AVAIL_GB=12` | n/a | 0 | 0 | 0 VRAM (12 GB RAM) |
| **whisper-fw**, **whisper-http** | faster-whisper small.en | CPU only (int8) | n/a | 0 | 0 | 0 VRAM |

## 2. Engine notes

### ninfer (ninfer-merged, build all-025; source `/mnt/Storage/ai/ninfer-3090/src-all-025`)

- **Qwen4 / Swift (`qwen4_exp`) is the risky one.** `program.h`: `vram_monitor = true`, `vram_grow_delay_seconds =
  30`. With no `--expert-cache-mib`, `VramControl` (`memory_plan.cpp`) re-reads free VRAM and **grows the expert
  pool into any free VRAM that stays free for 30 s**, in 4-chunk steps while busy and all at once when idle. It
  **shrinks** only when the device's free memory drops under half the headroom (default 256 MiB headless →
  128 MiB). A PyTorch neighbour that frees memory between jobs (ComfyUI, Jeveration with `empty_cache`) will see
  ninfer take that memory 30 s later and then hit OOM on its next job before ninfer gives it back.
- `--expert-cache-mib N` caps `max_frames` **and disables the elastic monitor** (`program.cpp:1390`: monitor only
  `if (demand.elastic && !options_.expert_cache_bytes)`). The pool is then sized once at start: `min(N, what fits
  in free VRAM − headroom − reserve)`. That is the cap to use when sharing.
- Total ≈ fixed (non-expert weights, MTP, vision, n-gram row cache, KV at `kv-capacity`) + graphs reserve +
  expert cache. `kv-capacity 262144` is already fixed in the Swift profile. So `--expert-cache-mib =
  vram_cap − fixed − reserve`. The startup line `VRAM sizing: free … to allocate … reserve … headroom … →
  expert frames N (x GiB)` gives `fixed` and `reserve` exactly; the router should read it once per model and keep
  it (or compute it as `vram_cap_mib − profile.vram_gib·1024`).
- Dense / Inkling: `--kv-capacity auto` sizes the KV pool once from free memory less 1 GiB. Replace `auto` by a
  number (positions) when sharing; it is then fixed-at-start. `--fit-context MIN` with `--vram-headroom-mib` is the
  dense equivalent of "fill, but leave N".
- No `cudaMallocAsync`/allocator fraction; ninfer's own allocations are planned, so after start its use is flat
  apart from the elastic expert pool.

### vxd (VoltaXceed-Dense, `/mnt/Storage/ai/vx-build/src`)

- No memory flag. The planner (`plan/dense_planner.cpp`) sets `usable_vram_budget = min(total − margin, free −
  margin)` from `cudaMemGetInfo` at start; if the model does not fit it engages "hybrid" (layers streamed from
  pinned RAM over PCIe) rather than failing. So on a shared card it silently becomes much slower instead of
  erroring, if it starts after its neighbour and the neighbour is big.
- Vision `--vision-mode auto` pins as many vision layers as spare VRAM allows; set `--vision-mode vram` or
  `hybrid` + `--vision-vram-layers N` for a fixed size. `hybrid_engine.cu` also grabs an optional ≤160 MiB fp16
  scratch if free.
- Size knobs: `--ctx` (INT8 KV; 128k in ours), `--drafter-mib`, `--kv-q8/--kv-f16`. Measured flat at 19,494 MiB
  for 11 hours. One request at a time, so no activation growth with load.

### sFNX (`/mnt/Storage/ai/sfnx-build`, docs `src/docs/memory.md`, `config.md`)

- Sizes its K/V pool's own pages from free VRAM after the expert slots and buffers, keeping
  `FNX_ARENA_RESERVE_MIB` (512) for graphs and cuBLAS. Short on VRAM, it moves more cold experts to RAM and logs
  `fnx: VRAM short by N MiB` (measured upstream with 2 GiB held: works, logits identical). The arena then trades
  expert slots for K/V pages inside one allocation, so it does not grow after start.
- Our last start left 6,964 / 8,391 MiB free on cards 0/1, so with Swift it does **not** fill the card; the
  pool's own pages stop at 2,584 (496k positions).
- To fix the footprint: `FNX_ARENA_BASE_PAGES=N` (documented "for the checks"), `FNX_EXPERT_RAM_GIB=N`
  (+ profile) to push experts out. The engine takes settings from `serve/*.json` `env` and the process env.
- It spans A+B as one server, so any role sharing A or B with it shares both.

### strata

Not running (qfn-llm compose app, no container). `--expert-cache auto` fills free VRAM at start; `--expert-cache N`
is a count of the largest expert blobs, so the byte cap needs the blob size. KV is in pinned RAM
(`--kv-resident 32768`). Retired with Flash-Next; listed for completeness.

### llama.cpp

Not running. Mainline `--fit on` (set in our defaults) fits the context/offload to free VRAM at start, so it is
fills-free; with `--fit off` and fixed `--ctx-size`, cache types and `--ubatch-size`, llama.cpp allocates KV and
the compute buffer up front and stays flat (fixed-at-start). The profiles' `notes` already carry measured
KV + compute sizes.

### ComfyUI (`comfyui-c-c`, ComfyUI e8665ca8, torch 2.7.1+cu126, `cudaMallocAsync`)

- Start script (`/mnt/Apps/ai/comfyui-truenas/scripts/comfyui-start.sh`): `--reserve-vram 1.5 --fp16-unet`.
- DynamicVRAM is **off** ("requires Pytorch 2.8 or later … Falling back to legacy ModelPatcher"), so
  `--vram-headroom` does nothing here; `--lowvram` is meaningful again (moves text encoders to CPU: 200 s per
  image per the script's note).
- `get_free_memory()` uses `torch.cuda.mem_get_info` (device-wide free, so neighbours are counted) plus torch's
  own reserved-but-free. Each model load needs `model size + EXTRA_RESERVED_VRAM` (= `--reserve-vram`) of that;
  if short it unloads other models or loads partially. **It never caps its total**: with smart memory it keeps
  every model resident until something needs the room (11.2 GiB idle right now).
- A hard cap needs `torch.cuda.set_per_process_memory_fraction` in the process: ComfyUI has no flag for it. Options:
  a tiny custom node or a `sitecustomize.py` in the data dir that reads an env such as `COMFY_MEM_FRACTION` (the
  Jeveration pattern). Combined with a matching `--reserve-vram` (so its planner believes the smaller card) this
  makes it OOM itself rather than its neighbour. With `cudaMallocAsync` the fraction is enforced by PyTorch's
  allocator wrapper; this needs a test on card C before relying on it.
- Add `--disable-smart-memory` (or `--cache-none`) on a shared card so it gives memory back after each job;
  costs a reload per job (cold Qwen-Image 84 s vs 48 s warm per the script's note).

### Jeveration (`/mnt/Storage/ai/jeveration-build`)

`jev_v100.py`: `if JEV_MEM_FRACTION: torch.cuda.set_per_process_memory_fraction(f, 0)`, and `empty_cache()` after
each request. The fraction is of the **card's total**, so the router must pass `vram_cap / card_total`, not a
share of free memory. The trial ran at 0.90 on the 16 GB card (≈14.2 GiB cap, peak 13.9 GiB reserved) beside
whisper-acft with ~0.7 GiB to spare at peak. The CUDA context and library handles are outside the fraction.

### whisper-acft, Chatterbox (jarvis-tts), kokoro

All PyTorch 2.6 servers with no cap. whisper-acft calls `empty_cache()` and sits at a steady 1,018 MiB;
Chatterbox (3.5 GiB) and kokoro (2.3 GiB for an 82M model) keep the caching allocator's peak. Each is a few lines
to add the Jeveration pattern (`set_per_process_memory_fraction` from an env) in our own packages
(`whisper-torch`, `chatterbox`/tts-nano, `kokoro-vp`). Kokoro and Chatterbox run on the Maxwell M4000 (card D),
which has no other tenants planned.

### sa3, whisper-fw, whisper-http, jeveration-cpu

CPU only (`NVIDIA_VISIBLE_DEVICES=void` / no device request). Their limit is RAM (`SA3_MIN_AVAIL_GB=12`,
`memory_gib` in the TOML), not VRAM.

## 3. How the router passes arguments and env today

- Docker engines (`ninfer`, `ninfer-merged`, `llamacpp`, `sfnx`, `vxd`): `run.docker` is an argv template
  rendered by `control/resolve.rs`. Placeholders: `{card}`, `{card_lc}`, `{gpu_uuid}`, `{cpus}`, `{port}`,
  `{image}`, `{build_dir}`, `{model_*}`, `{served_id}`, `{lanes}`, `{ctx}`, `{var:*}`, plus the list
  placeholders `{options}` (engine `defaults` overlaid with the profile's/layout's `options`, rendered GNU-style
  `--k v`), `{opt_args:K}` (per-option argv templates, with `{value}` and `{value_x_lanes}`), `{env_args}`
  (the profile's `env`, upper-case keys only, as `-e K=V`), `{mems_args}`, `{label_args}`, `{key_args}`,
  `{key_mount_args}`. Option values are themselves rendered with the same vars, so
  `expert-cache-mib = "{vram_cap_mib}"` would already work once the var exists.
- `fixed` lists the options a layout may not set; sFNX and vxd hard-code most of their command (sFNX's options
  live in a JSON file mounted from the host; vxd's are inline argv), so they have no `{options}` hook today.
- Package engines (ComfyUI, whisper-acft, kokoro, jarvis-tts, sa3): `package.params` feed the manifest's
  `{{param.x}}` templates; `package.env` (`PackageRef.env`) adds container env. `packages.rs` sets
  `s.limits = Limits::default()` (cpus/mem_gib only, no VRAM). No card or cap value reaches a package today.
- There is no `vram_gib` template var. The fit check (`validate.rs:1109`) is static: `artifact.vram_gib +
  profile.vram_gib ≤ card.vram_gib − reserve_gib − standing memory_gib`.

## 4. Recommendation

### 4.1 New template vars, per role

Computed by the planner for each role on a card, available in `run.docker`, option values, profile `env`, and
(as `{{role.*}}`) in package params/env:

| Var | Value |
|---|---|
| `{vram_cap_mib}` / `{vram_cap_gib}` | the role's `vram_gib` (or, when absent, its model + profile estimate) |
| `{vram_fraction}` | `vram_cap / card.vram_gib`, 3 decimals: for PyTorch `set_per_process_memory_fraction` |
| `{vram_leave_mib}` | card − reserve − this role's cap: what the engine must leave free (for "headroom" flags) |
| `{card_vram_mib}` | the card's size |

Each engine definition then says how it applies the cap (new key `vram_cap`, one of `flag`, `env`, `fraction`,
`order`, `none`) so the planner knows which engines are safe to place where.

### 4.2 Per engine

| Engine | Apply the cap as | Reliability | Start order on a shared card |
|---|---|---|---|
| ninfer qwen4/Swift | `expert-cache-mib = vram_cap_mib − fixed_mib` (fixed from the startup line, or `profile.vram_gib`), and keep `kv-capacity` a number. **Always** set it when the card has another role: this also turns off the elastic grow | fixed-at-start; good | any |
| ninfer dense/Inkling | `kv-capacity = <positions>` instead of `auto` (or `fit-context` + `vram-headroom-mib = {vram_leave_mib}`) | fixed-at-start | any with a number; last with `auto`/fit |
| vxd | fixed `--ctx`, `--vision-mode vram` or `hybrid --vision-vram-layers N`; give the role `vram_gib` = measured (19.5). Make its argv take `{options}` | fixed-at-start, but degrades to RAM streaming silently if short | start **first** (so it sees the room it planned for) and check its log for hybrid mode |
| sFNX | `FNX_ARENA_RESERVE_MIB = {vram_leave_mib}` in env, or `FNX_ARENA_BASE_PAGES` + `FNX_EXPERT_RAM_GIB` for a fixed size | fixed-at-start | two-card engine: sharing A or B means sharing both; prefer not to share |
| llamacpp | `fit = off` + explicit ctx/ubatch/cache types (or `fit-target`-style margin = `{vram_leave_mib}`) | fixed-at-start | any with fit off |
| strata | `--expert-cache N` (count) | fixed-at-start | retired; do not share |
| ComfyUI | add a `COMFY_MEM_FRACTION={vram_fraction}` hook (sitecustomize or custom node) + `--reserve-vram` = card − cap so its planner sees the smaller card + `--disable-smart-memory` | hard for torch allocations once the hook exists; **soft today** | **last** until the hook exists |
| Jeveration (GPU) | `JEV_MEM_FRACTION={vram_fraction}` (already there) | hard for torch allocations; context outside | any |
| whisper-acft, Chatterbox, kokoro | add the same env → `set_per_process_memory_fraction` in our three packages; until then declare their measured size | none today, but small and steady | any (start them first; they never grow much) |
| sa3, whisper-fw, whisper-http, jeveration-cpu | none (CPU) | n/a | n/a |

### 4.3 Rules for the planner

1. **Budget per role = cap + 0.5 GiB CUDA context/library overhead** unless the role's measured figure already
   includes it (all `nvidia-smi` numbers above do). Keep the card's `reserve_gib` (1.5) once per card, not per
   role.
2. **Only one fills-free engine per card, and it starts last.** Today that means ComfyUI (soft) and any LLM engine
   left on `auto`. If two roles on a card are both fills-free, refuse the layout (warn is not enough: the second
   start will either OOM or, for vxd, silently stream from RAM).
3. **ninfer Qwen4/Swift never runs elastic on a shared card.** Without `--expert-cache-mib` it takes back any
   memory a neighbour frees within 30 s; this is the most likely cause of intermittent OOMs in a mixed layout.
4. Start order on a card: capped/fixed roles first (largest first), then the one fills-free role. Stop in reverse.
5. After each start, compare `nvidia-smi` per-process use against the role's cap; over by more than 0.5 GiB is a
   warning in the plan (fits the "over budget only warns" decision).
6. Card fit check moves from `artifact + profile ≤ card − reserve − standing` to `Σ role budgets ≤ card −
   reserve`, with standing engines now ordinary `keep = true` roles.

### 4.4 Engines that cannot be capped today

- **ComfyUI**: no total cap; soft planner plus smart-memory caching. Last on its card, or alone, until the
  fraction hook is added and tested.
- **vxd**: no cap flag; its size is fixed by its options, but it adapts downward to free VRAM by streaming from
  RAM. Start it first, or give it a card of its own.
- **whisper-acft, Chatterbox, kokoro**: no cap, but small and flat; acceptable as "declared size" roles. A
  fraction env in our own packages fixes this cheaply.
- **sFNX**: cappable by env but spans two cards; treat as whole-pair.

### 4.5 What the §3 example layout would do

- `B = ninfer qwen3-9b (12) + comfyui (18)`: 30 GiB of 32 − 1.5 reserve = 30.5: fits on paper with 0.5 GiB to
  spare, which two CUDA contexts already eat. Needs ninfer with a fixed `kv-capacity`, ComfyUI last and with
  the fraction hook; otherwise ComfyUI's Qwen-Image (11-14 GiB measured) fits but LTX video may not.
- `C = jeveration (keep) + whisper-acft (keep)`: proven in the trial (14.8 of 16 GB, ~0.7 GiB free at peak) with
  `JEV_MEM_FRACTION=0.90`. ComfyUI cannot join them on C (11.2 GiB idle).
