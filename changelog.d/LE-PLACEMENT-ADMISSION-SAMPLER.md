`pg-spawnd health sample-placement [--state PATH]` snapshots the fleet's existing
host-ready cache and registry RAM floors beside the run records. Run it after
the readiness refresh to get a same-hour measurement. Health reports now show
hourly launches, sampled RAM and its availability, and warn when writers use
one host while another ready writer host met its RAM floor that hour.
