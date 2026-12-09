# Project Guidelines (`awoo`)

Repository: `aren209/awoo` (`main` branch on `origin`).

## GitHub Sync & Release Policy

Always keep GitHub synchronized with local project updates:

1. **Commit and push every completed update:** After finishing and verifying any requested changes to code, scripts, workflows, or documentation, commit the changes with a clear commit message and push to `origin/main` (unless the user explicitly asks to keep changes local).
2. **Verify before pushing:**
   - Whenever Rust source files or `Cargo.toml` change, run tests first using the local build cache directory:
     ```powershell
     $env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\dictator-target"
     cargo test --workspace
     ```
   - Check `git status` to ensure no build artifacts, logs, models, or temporary outputs (`target/`, `dist/`, `release-assets/`, `smoke-out/`, `demo-frames/`, `*.log`) are staged.
3. **Publishing releases for user-facing updates:** When shipping a new release version (`vX.Y.Z`) with user-facing features or bug fixes:
   - Bump the version consistently in `crates/dictator-app/Cargo.toml` and `crates/dictator-app/assets/dictator.rc` (`FILEVERSION`, `PRODUCTVERSION`, `FileVersion`, `ProductVersion`), and keep `Cargo.lock` up to date.
   - Update `README.md` (and `docs/assets/*` via `awoo.exe --render-*` if UI/visuals changed).
   - Commit and push `main` first (`git push origin main`).
   - Create an annotated tag and push it separately so `.github/workflows/release.yml` reliably triggers on `refs/tags/v*`:
     ```powershell
     git tag -a vX.Y.Z -m "awoo vX.Y.Z"
     git push origin vX.Y.Z
     ```
   - Verify with `gh run list` and `gh release view vX.Y.Z` that `Release & CI` succeeds and attaches `awoo-windows-x64.zip`, `SHA256SUMS.txt`, `install.ps1`, and `uninstall.ps1`. (If needed, a tag release can be re-triggered with `gh workflow run release.yml --ref vX.Y.Z`.)

## Local Build Convention

- Always set `$env:CARGO_TARGET_DIR = "$env:LOCALAPPDATA\dictator-target"` (matching `scripts/build.ps1` and `scripts/run.ps1`) so Cargo does not create a large `target/` directory inside the OneDrive workspace.
- Workspace crates: `dictator-protocol`, `dictator-core`, `dictator-hud`, `dictator-app` (binary: `awoo.exe`), `tinyasr-cli`.
