The Rust Keeper CLI sends definition previews with a guard that makes a server on the preceding release refuse the batch before any create.
Role-scoped previews and the pg client use the guarded Rust request even when a role points at an older client checkout.
