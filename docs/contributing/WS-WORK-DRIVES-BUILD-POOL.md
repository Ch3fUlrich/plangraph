# Cargo placement during preflight

Preflight uses the build placement it inherits from the supervisor or resolves it
in its own environment. Plain pre-push invocations must inherit the build-mount
configuration to use the mount pool. See the
[disk admission and build mounts guide](../operations/spawner-disk-admission.md).

When Cargo tests run inside fast checks, they use the matching bridge built in
the leased slot alongside the jail helper.
