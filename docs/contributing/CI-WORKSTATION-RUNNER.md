# Reading Dell CI scratch receipts

An empty job list with a Rustup preflight reason means the runner could not verify
Rustup on the execution host's PATH. Once jobs start, each job's `steps` lists the
scratch, sandbox, and cleanup stages reached. Use `failed_step` to locate a failure
or timeout, including a stall during Rust toolchain setup or PostgreSQL cleanup.
