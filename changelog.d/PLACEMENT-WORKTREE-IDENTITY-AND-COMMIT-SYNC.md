Spawner public-repository admission resolves a checkout by its Git common
directory, so a linked worktree at any depth counts as its registered public
repository. A remote placement bundles the checkout's commits that no `origin`
ref contains, fetches them into a private placement ref on the target, rewrites
a native writer's `base_ref` to it, and refuses unless the target ref resolves
to the card's commit. A controller registered with `roles: []` and zero run
capacity takes implementation work only after every connected worker refuses,
and its decision names each refusal.
