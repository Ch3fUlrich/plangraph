`land-train tick` closes a frozen READY selection after one hour or when three heads are ready. It reuses the train builder, replaces waiting trains through a single pull request and requests full CI on that replacement.
The timer recognizes train PRs when the origin slug differs from GitHub's capitalization.
