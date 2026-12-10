# Release evidence

Signed results of the clean-machine new-user gate:
`release-evidence/<version>/<commit>/`, where `<commit>` is the commit the
gate tested. There are bundles for 1.5.0 (every path then required) and for
1.5.1 (`A-x86`, `A-arm` and `C1-browser-webkit` of the required paths).

Through 1.5.3, `release.yml` refused to publish a tag unless a bundle here
passed every required path in [docs/RELEASE_GATE.md](../docs/RELEASE_GATE.md)
and was signed by a key in [.axocoatl/gate-keys](../.axocoatl/gate-keys), or
the logged override was used. Since 2026-12-10 that document requires no
path, so `release.yml` refuses every tag unless the override is used,
whatever bundle is here.

Make a bundle with `scripts/release-gate/collect-evidence.sh`, which signs it
with the gate account's signing key (`~/.axocoatl-gate-signer`, made once with
`collect-evidence.sh --init-signer`); never edit one by hand (its manifest
lists every file's SHA-256, and the signature covers the manifest). Check it with
`node scripts/release-gate/check-evidence.mjs --version X.Y.Z --tag-commit "$(git rev-parse HEAD)"`.
While no path is required that check refuses; a bundle's signature and files
can still be checked with
`node scripts/release-gate/evidence.mjs verify-bundle release-evidence/<version>/<commit> --keys .axocoatl/gate-keys`.
