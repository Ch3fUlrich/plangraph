# Weekly landing metrics

Run `plangraph five-numbers OWNER/REPO EVIDENCE_DIR [UNTIL_MONDAY_UTC]` on the
telemetry host. The report covers the last complete Monday-to-Monday UTC week.
Pass a Monday as `YYYY-MM-DD` to replay that week's report. The command requires
all 168 hours of throughput collection and an authenticated Keeper and GitHub
Actions reader. The JSON on stdout contains the same report as the
`weekly_five_numbers` row in the landing database and the private
`OWNER/REPO/UNTIL_MONDAY_UTC.json` file in the configured evidence directory.

| Metric | Query and sample |
| --- | --- |
| Cost per landed item | Prorate the project's monthly subscription budget by the UTC calendar days in each month. Add the configured USD rate times minutes from every completed attempt of the tests workflow runs created that week. Round each started job up to a minute. Divide by distinct items in `throughput_item_landing`. This is a budget estimate using a blended CI rate. |
| Operator turns per landed item | Count distinct human turn references in the operator pin ledger within the week and divide by distinct landed items. |
| Review-seat share | Divide started review runs by started implement and review runs with a matching Keeper project and a process id or served model. Deduplicate by run id and exclude mirrored receipts. |
| Time to merge | Average the elapsed seconds from the last recorded part acceptance to the merge for trains with complete acceptance timestamps in Keeper's merge journal. |
| Green train share | Group tests workflow runs by `batch/` branch. Count the first observed, completed `ci-gate` per branch and divide the number whose gate and workflow both succeeded by the number with a recorded gate. Later retries stay in CI costs. |

Every ratio records its sample size and yields null when its denominator is
zero. The command reports a missing input, an incomplete CI attempt, or missing
throughput coverage as an error.

The Monday 03:00 UTC timer reads the normal Keeper settings in `plangraph.env`
and the landing database and run roots in `throughput.env`. Set the following
values in `five-numbers.env` on the telemetry host.

| Key | Value |
| --- | --- |
| `PLANGRAPH_WEEKLY_OPERATOR_DATA` | Checkout containing the operator-turns ledger |
| `PLANGRAPH_WEEKLY_KEEPER_PROJECT` | Keeper project key |
| `PLANGRAPH_WEEKLY_MONTHLY_USD` | Monthly subscription amount attributed to this project |
| `PLANGRAPH_WEEKLY_CI_USD_PER_MINUTE` | Blended CI cost per minute |
| `PLANGRAPH_WEEKLY_EVIDENCE_DIR` | Private directory for the dated reports |
