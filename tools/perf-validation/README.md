# Rustyfiles performance validation (separate tooling branch)

This branch exists solely to validate **9fb0387ae085a80274ee2bbd995381f2117cc40c** against upstream **9f1bef4d87d2af02353a087c95ccd5eeb08dad9a**. It is not a release branch and should not be merged into either main branch. The actual performance changes remain on `perf-fast-folder-matching`, and the regular CI draft is [#1](https://github.com/mwbra130/rustyfiles/pull/1).

## Run

The comparison workflow runs on Windows upon changes to this tooling branch. For the authoritative GUI comparison, use the same interactive Windows desktop, ideally a disposable test account or machine, with real graphics support. In a fresh PowerShell 7 window:

```powershell
git clone -b perf-validation-tools https://github.com/mwbra130/rustyfiles.git rustyfiles-validation
cd rustyfiles-validation
pwsh -NoProfile -File tools/perf-validation/Compare.ps1
```

Allow substantial disk space and time for Cargo's release builds, the test executables, and the 100,000-file/1 GB workloads. The script creates a new GUID-named scratch directory under TEMP (or `-ScratchParent` on a drive you choose). It **does not install either executable**, change the system shell or terminate Explorer. It does not read or replace your normal Rustyfiles settings. Only exact scratch-built copies are closed. It retains the scratch evidence and worktrees for inspection; no automatic deletion of your project or worktrees. Use `-WorkspaceTests` on a disposable test Windows machine if you want to repeat the full existing workspace tests on both versions; normal candidate CI independently runs those tests.

- Default: three alternating engine runs per version, three measured GUI runs after one warm-up for each folder.
- `-EngineRuns 5 -GuiRuns 5` collects more samples.
- `-Headless` intentionally omits GUI timings; never use that mode to claim startup or thumbnail UI speed.
- Each engine run verifies generated file bytes through copy, move, ZIP extraction, and deletion of a generated copy while the original remains intact. It also verifies the 100,000-file listing count and the 100 indexed matches.
- The built-in Settings speed-test engine functions run on isolated generated data. The test harness is injected into detached worktrees only after the exact baseline and optimized release executables have been built. No production source or settings are modified.
- Raw JSON reports, executable SHA-256 hashes, Rust toolchain, exact commit IDs and comparison CSV remain in the reported scratch folder. A measurement with a missing sample or a timed-out/shared window is not silently treated as success. Repeated medians outside a review band of 10% and at least 2 ms (or 4 MB for memory) are flagged for manual repetition and investigation; this is a review threshold, not a proof of statistical significance or a guarantee.
- A hosted runner may lack a usable interactive graphics desktop; a failed or unavailable GUI measurement must be repeated locally. Native engine numbers include filesystem and storage costs and differ from isolated CPU microbenchmarks.

The app's own existing CI must also pass the workspace tests, release builds, Windows ARM64 build, and Linux checks. Do not merge solely because a microbenchmark is faster. If a test fails, run the same test on baseline before assigning blame.
