# Security policy

## Reporting a vulnerability

Do not open a public issue or pull request for a security vulnerability.

Use GitHub private vulnerability reporting: open the repository's **Security** tab and choose **Report a vulnerability**. Include the affected commit or release tag, minimal reproduction steps, and the security impact.

## Supported versions

`editxr` is in pre-1.0 (`0.x`) development. Security fixes are applied to the `main` branch and included in the next GitHub Release; older snapshots do not receive backports.

## Dependency advisories

CI runs `cargo deny check` against `deny.toml` (advisories, licenses, bans, and sources).
