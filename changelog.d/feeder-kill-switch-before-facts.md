Under feeder.off, a feeder tick whose fact gathering fails (for example an unreadable Windows RAM probe in WSL) refuses with kill_switch and exits 0 instead of failing the pg-feeder unit.
