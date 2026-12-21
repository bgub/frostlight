# Review and export source

Use Python 3.11+ from the project root. The [allowlist](../scripts/alpha-source.files)
names each public file. Review additions, keep one path per line in
`LC_ALL=C` sort order and check the exported tree before building.

```bash
set -euo pipefail
scripts/alpha-source list
stage=$(mktemp -d)
name=frostlight-alpha-source
scripts/alpha-source export "$stage/$name"
python3 scripts/release-preflight --release --tree "$stage/$name"
```

The exporter reads working files directly, including uncommitted changes.
It rejects symlinks and requires a new directory outside the checkout.
Files become 0755 if owner-executable, otherwise 0644. Use `list -0` for
NUL-delimited UTF-8 paths. CI also checks the public commit against this list.

Keep the workspace lockfile, packaging tools, CI and tests in the export. Local
benchmarks, notes and build outputs stay private. Review the
[licensing notes](licensing.md) and contents manually before sharing.

## Reproduce the archive

In the same shell, before running the [builds](../CONTRIBUTING.md) in the
export, use GNU tar and gzip on Linux. Fixed order, modes, ownership and
timestamps make repeated runs comparable with the same tool versions.

```bash
cd "$stage"
LC_ALL=C tar --format=ustar --sort=name --mtime=@0 --owner=0 --group=0 \
    --numeric-owner --mode='u+rwX,go+rX,go-w' -cf - "$name" | gzip -n > "$name.tar.gz"
sha256sum "$name.tar.gz" > "$name.tar.gz.sha256"
sha256sum -c "$name.tar.gz.sha256"
```
