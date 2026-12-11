Make plangraph the only home of the OmniRoute setup (operator 2026-12-10):
move the model registry, its renders, tools, GO gate, client surfaces and
tests from AutoOS b778a652 into catalog/, tools/, deploy/omniroute/ and
tests/omniroute/; the appliers resolve everything from this checkout.
Carry base_from_keys (146bcb1e) and add the emergency-only local Qwen4 model
local/qwen4-35b-a3b as two keyed provider nodes (Windows first, cloud GPU
second) that no other combo or fallback chain names.
Reconcile the registry with GEMINI-FLASH-RETIRED so the render equals the
committed combos.json; retire the vendored AutoOS fixture of the
routing-registry skill guards, which now read this checkout.
