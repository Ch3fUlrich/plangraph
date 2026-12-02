Settings now reads and saves auto, piecewise or batch through one Rust MCP
settings implementation, using the existing user config loader and atomic writer.
Repository overrides remain visible; auto shows S2's resolved mode and reason.
A Rust loopback host connects self-contained HTML exports to that tool without
exposing other tools. Rust endpoint and HTTP tests plus the existing executable page harness cover
persistence, invalid values, overrides, auto resolution and refused saves.

Auto resolution supplies the planner's minimum positive token estimate, so
the real routing boundary accepts the settings request.

Opening the Settings page now loads Work mode through the shared page router
and displays a loading status while the initial read is pending.
