Fast checks and ordinary pull requests use affected test selection. Train branches can request full local selection with `fast-checks --train`.
An affected test file included by a Rust unit module selects its named tests even when it has no standalone integration target.
