<!-- One-line summary of the change -->

## Checklist

- [ ] `cargo fmt --check` and `cargo test --workspace` pass
- [ ] `npm run build` passes, and `cd e2e && npm test` if the web UI or API changed
- [ ] Guide pages under `docs/guide/` updated if behaviour changed
- [ ] `gh actions-lock` rerun if a `uses:` line changed
- [ ] No secrets, credentials or deployment data
