# Security Policy

## Trust Model

The NetcodePlus launcher uses an offline-signed manifest model so that
update integrity does not depend on TLS, on GitHub's hosting, or on any
CDN being uncompromised.

- Two kinds of root **public** key are compiled into the launcher binary at
  build time: one Ed25519 (minisign) key, and SLH-DSA-SHA2-256s (FIPS 205,
  post-quantum) keys: an everyday key and an offline backup.
- The release manifest must carry **both** signatures, the Ed25519 one and an
  SLH-DSA one. The two rest on unrelated mathematics, so a break of elliptic
  curves alone, by a quantum computer or otherwise, does not let anyone forge
  an update.
- The matching **private** keys are stored encrypted, are only unlocked by the
  maintainer at signing time, and are never present on a build server.
- Connections offer hybrid post-quantum key exchange (X25519MLKEM768) first,
  so recorded logins stay private even if X25519 is broken later. Update
  integrity never depends on TLS.
- Every pak entry in the manifest carries a SHA-256 hash. The launcher
  refuses to install a pak whose downloaded bytes do not match.
- The launcher's own update entry may carry a SHA-256 + size. When it
  does, the launcher downloads, verifies, and only then relaunches into
  the new exe — so the signed manifest transitively protects the launcher
  binary on self-update (a swapped or tampered exe fails the check and is
  discarded). Older manifests without these fields fall back to a
  notify-only link.
- Manifests carry an `expires_at` timestamp. Stale signed manifests are
  rejected even if the signature itself is still cryptographically
  valid.
- Manifests carry a `min_launcher_version`. A launcher older than the
  required version refuses to apply the update and prompts the user to
  upgrade the launcher first.

### What this defends against

| Threat | Mitigation |
|---|---|
| GitHub account or organisation compromise | Manifest signing key is offline; an attacker who controls the host cannot forge a signed manifest. |
| MITM on the manifest or pak download | Both manifest signatures verified against the compiled-in public keys before parsing JSON. |
| Forged Ed25519 signature (broken curve or stolen key) | The second, SLH-DSA signature does not verify, so the manifest is refused. |
| Replay of an old, signed manifest | `expires_at` is enforced before any install action. |
| Pak bytes swapped at the host | SHA-256 of the downloaded file is compared against the value in the signed manifest, before atomic replace. |
| Launcher exe swapped on self-update | When the manifest's launcher entry carries a SHA-256, the self-downloaded exe is verified against it before it is ever run. |
| Downgrade attack against the launcher | `min_launcher_version` is checked before applying an update. |

### What this does NOT defend against

- The **initial** launcher download, or a malicious launcher binary
  itself. The trust root is the binary, so the binary's own distribution
  (the first install — before any signed manifest is involved) must be
  protected by code signing (planned via
  [SignPath Foundation](https://signpath.org/)). Self-update *is* now
  verified against the signed manifest (above), but the first install is
  not.
- Compromise of both signing keys together.
- Vulnerabilities in Unreal Tournament 4 itself, or in third-party paks
  that the launcher merely keeps up to date.

## Reporting a Vulnerability

Please report security issues **privately** to:

- Email: `<security-contact-tbd>`
- GPG fingerprint: `<TBD>`

Please do **not** open a public GitHub issue for security reports.

We aim to acknowledge reports within 72 hours and to ship a fix within
30 days for high-severity issues. Coordinated disclosure preferred.

## Supported Versions

Only the latest released version of the launcher receives security
fixes. Older versions are out of scope.
