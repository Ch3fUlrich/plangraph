# Accepted heads and seat policy changes

The waiting list follows the exact reviewed head when the part pull request
moves. Each verified train archives its original part heads under the exact
train commit in the Git common directory. An archived part is delivered when
that train commit is proved in main. An open train at the same exact commit
covers its frozen parts while it waits to land.

When an available historical ACCEPT stops counting, the oversight check queues
the original head on the owning worker. The queue pins the native run,
session, checkout, head, round, and effective seat policy. It uses the native
recheck protocol without a new writer turn. Retries of the same policy use
the pinned request. The waiting list names an unacknowledged recheck after
the hour threshold.
