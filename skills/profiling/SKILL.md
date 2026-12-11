---
name: profiling
description: Measure and optimize expensive computation or I/O while preserving results. Use when writing or changing heavy code, tuning a hot path, or choosing a CPU or CUDA implementation.
---

# Profile heavy code

Apply this skill to computation or I/O that can materially affect runtime,
throughput, or resource use. Text-only edits and ordinary glue code need no profile.

1. Profile on a realistic input before editing. Use `py-spy` or `cProfile` for
   Python, `torch.profiler` for tensors, and `cargo flamegraph` or `samply` for Rust.
   Record the input size, host, tool, and elapsed time. Keep the setup and input
   fixed across the comparison.
2. Change the largest measured cost. Run the same profile again and check how
   much the complete workload improved.
3. Run the old and new versions on the same inputs. Require exact equality for
   deterministic outputs. For floating-point results, state the absolute or
   relative tolerance before the comparison and verify both representative
   inputs and boundary cases.
4. Record before and after times, input size, host, and the equality check in
   the commit message. Use the [evidence-acquisition skill](../evidence-acquisition/SKILL.md)
   when collecting evidence about throughput or end-to-end impact.

For numeric code, keep a NumPy or Numba CPU implementation. Benchmark a
Torch/CUDA implementation when the project already supports it.
Include transfer time in the realistic end-to-end timing and use the faster implementation by
default with a CPU fallback. Measure BLAS-bound jobs on both supported paths.

## Worked example

Profile `spawn_command` in `src/plangraph/spawner/notify.py` with `cProfile`. Compare
the parent of `e52097177` with that commit. On Linux x86-64 with only system
directories on PATH, render 10,000 distinct `wait` commands. Measure five passes
per revision and compare the complete lists of rendered commands.

The old profile attributed 3.20 s of 5.80 s to repeated `Path.resolve` calls.
Resolving the command head once per process eliminated that repeated lookup.
The median unprofiled pass went from 2,800.47 ms to 26.47 ms. All 10,000 command
strings matched exactly in order and content. This comparison measures command
rendering. A separate run-record benchmark is needed to measure end-to-end gain.
