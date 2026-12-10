Add `opencode-go-subq-savant` (`opencode-go/subq-savant-1.4-free`, `subq` family, 4M context, `research`/`review` only) with extended stall bounds, large-context (`> 1m`) route preference, and daily-cap fallthrough (D-7190).
SubQ stall bounds now apply per chosen leg in the SpawnService path and to the stall probe while the run is alive (D-7190 fix round 1).
D-7192: SubQ Savant is the second review seat ahead of deepseek (free, owner wants its review data), keeps its long bounds and stays refused for implement.
