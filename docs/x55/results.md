# X55 measurement notes

## Long-session memory test

One Powkiddy X55 (RK3566, Mali-G52, 2 GB RAM, ROCKNIX ARM64 Linux), *Natsu no Kusari* (YU-RIS 0.481), Vulkan desktop presentation, audio enabled. The binary was built with the Rust `fast` profile and mimalloc from the local v5 integration. Public source was consolidated onto upstream `28eb8a3`. The measured binary predates publication. This was a memory stress test, not a stable 30 FPS claim.

| Observation | Result |
| --- | ---: |
| Timed run | 40 minutes, stopped by timeout |
| Last sampled engine frame | 54,240 |
| Highest sampled process VmRSS | 1,124,888 KiB |
| Lowest sampled system MemAvailable | 330,888 KiB |
| Observed OOM events during this run | 0 |

[Numeric samples](memory.csv) are taken about every 30 seconds while the game process was present. VmRSS comes from the process status, MemAvailable from system meminfo. These are sampled values. The last sample precedes timeout. The raw Mali driver counter is excluded because its unit was not independently established. It must not be added to RSS.

### Workload

1. Use a copy of a dialogue save with the same game build and font. Request 60 FPS with pipeline prewarming on and mailbox presentation. The tested translation used GBK.
2. Set asset cache to 96 MiB and prefetch to 32 MiB. Enable the following options in addition to the [desktop launch parameters](guide.md).
3. After loading, start advancing around engine frame 3,700, once every 40 frames at game coordinates (900, 600). Stop after 2,400 seconds or 60,000 frames, whichever comes first. Saves and game files are not distributed.

```sh
export YURIS_PRESENT_MODE=mailbox YURIS_DESKTOP_FPS_LOG=1
export YURIS_FAST_LOOPS=1 YURIS_IF_SKIP=1 YURIS_PUMP=1
export YURIS_NATIVE=keycheck,xyref3,xyref2
export YURIS_REDRAW=reuse YURIS_DIRTY=replay
```

Several factors changed from the earlier OOM incident, including cache budgets, hidden-layer history compaction and surface reuse. A shorter comparison run without the new pool also reached its 22.5-minute timeout. The data do not isolate the effect of each change or establish multi-hour stability. RSS was still higher at the end than at 30 minutes.

## Separate host replay

In a 9,000-frame software-adapter replay the tracked texture creation count fell from 8,417 to 470 with the pool changes. Captures matched the baseline at frames 3,600, 4,584 and 9,000. This checks three images, not every frame. Allocation counts on this host do not measure resident Mali memory or handheld frame rate.
