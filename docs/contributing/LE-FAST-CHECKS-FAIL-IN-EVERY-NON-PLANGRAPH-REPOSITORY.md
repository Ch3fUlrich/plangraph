# Fast checks across repositories

Fast checks use `tools/ci_select.py` when it exists in the checkout or merge-base. Deleting the selector from the checked head fails the check.
Otherwise, the merge-base may declare an executable `.plangraph/fast-checks`. Fast checks run its committed bytes from private scratch, with the checked checkout as cwd and the requested base as its sole argument.
Changes to the declaration take effect when they reach the merge-base. The script can still read files from the checked checkout.
Without either gate, fast checks warn and run only `git diff --check <base>`. A base that cannot be resolved fails closed.
Only selector checks lease a Cargo pool slot. Owned runs continue to publish exact-head receipts.
