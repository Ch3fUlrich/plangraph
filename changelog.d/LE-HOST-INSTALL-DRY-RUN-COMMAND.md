The host install dry run now reports missing environment keys, referenced paths,
and release artifacts through the same command that deploy planning uses.
The normal host tooling deployment publishes the updated `plangraph` CLI through
`host-sync --install-release`.
