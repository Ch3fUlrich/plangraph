Connect, repo-sync, HTTP, liveness and breaker fixtures isolate the deadline or host state they exercise.
The HTTP fixture keeps a separate response bound so the short client timeout is tested independently of its global watchdog.
