# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `0.1.x` (`main`) | Yes |

## Reporting a Vulnerability

Please **do not** report security vulnerabilities through public GitHub issues.

Instead, use **GitHub Private Vulnerability Reporting** (`Security` -> `Advisories` -> `Report a vulnerability`) on this repository. Include:
- Affected component, command, or endpoint.
- Minimal reproduction steps or proof-of-concept.
- Estimated impact (e.g., authz bypass, OOM/DoS, secret exposure, supply-chain issue).

We aim to acknowledge reports within 72 hours and coordinate a fix before public disclosure.

## Security Architecture Notes

- **Least-privilege runtime:** Non-root container (`10001:10001`), read-only root filesystem, `cap_drop: [ALL]`, `no-new-privileges:true`, loopback-only `/healthz` and `/metrics` (`127.0.0.1:9095`).
- **Fail-closed admin authorization:** Group admin commands reject messages without verified administrator membership; `/qsettings` callbacks validate both origin chat and scope ownership.
- **Bounded parsing & rendering:** Telegram downloads (10 MiB), HTTP reads (512 KiB–2 MiB), image decoding (`4096x4096`, 64 MiB alloc cap on blocking pool), and quote canvas dimensions (`<= 8192px` height / `16M` pixels) are strictly bounded.
- **Supply chain:** All GitHub Actions are pinned to 40-character commit SHAs, base container images are pinned by SHA-256 digest, and CI gates releases with `BetterLeaks`, `cargo-audit`, `cargo-deny`, `OSV-Scanner`, `CodeQL`, `Semgrep`, `Hadolint`, `actionlint`, `shellcheck`, `Trivy`, CycloneDX SBOM, and SLSA build provenance.
