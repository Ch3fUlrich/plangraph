Collect UTC hourly and daily throughput in the existing landing telemetry
database. Compare commits and keeper closures over time alongside train
duration, native writer activity, acceptance latency, usage and quota samples.
Collection and reporting use bundled SQLite.
Attribute acceptances and commit counts to verified landing parts and preserve
account, window and reset in quota rows. Report hourly and daily batch counts.
