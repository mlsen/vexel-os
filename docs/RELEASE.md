# VEXEL OS — Release & Cloudflare R2 Setup

VEXEL OS publishes its universal bootable Live-/Installer-ISO (`vexel-os-<tag>-x86_64-linux.iso`, ~3.3 GiB, works both offline and online) via [.github/workflows/release.yml](../.github/workflows/release.yml). An optional online-only variant (`iso-online`) can still be built manually via `workflow_dispatch`.

Because full graphical Linux ISOs with complete hardware firmware exceed GitHub's 2 GiB release asset limit, the workflow uploads the `.iso` images and `SHA256SUMS` to **Cloudflare R2** (or any S3-compatible object storage such as Hetzner Object Storage) and publishes a GitHub Release with direct download links and checksums.

---

## 1. One-Time Cloudflare R2 Setup

1. In the **Cloudflare Dashboard → R2 Object Storage**, create a bucket (e.g. `vexel-os-releases`).
2. Expose the bucket publicly via a **Custom Domain** (recommended, e.g. `dl.vexel-os.org` on a Cloudflare DNS zone — avoids `r2.dev` rate limits).
3. Create an **R2 API Token** (**R2 → Manage R2 API Tokens → Create API Token**):
   - Permissions: **Object Read & Write**
   - Scope: restrict to the `vexel-os-releases` bucket only
   - Copy the **Access Key ID**, **Secret Access Key**, and **S3 Endpoint** (`https://<ACCOUNT_ID>.r2.cloudflarestorage.com`).

---

## 2. GitHub Repository Secrets & Variables

Configure under **GitHub Repo → Settings → Secrets and variables → Actions**:

### Secrets
| Name | Value |
|---|---|
| `R2_ENDPOINT` | `https://<ACCOUNT_ID>.r2.cloudflarestorage.com` *(or Hetzner S3 endpoint)* |
| `R2_BUCKET` | Bucket name (e.g. `vexel-os-releases`) |
| `R2_ACCESS_KEY_ID` | R2 / S3 Access Key ID |
| `R2_SECRET_ACCESS_KEY` | R2 / S3 Secret Access Key |

### Variables
| Name | Value |
|---|---|
| `R2_PUBLIC_URL` | Public base URL without trailing slash (e.g. `https://dl.vexel-os.org`) |
| `R2_REGION` *(optional)* | S3 region; defaults to `auto` for Cloudflare R2 (set e.g. `fsn1` for Hetzner) |

---

## 3. Cutting a Release

### Before tagging
```bash
nix develop --command python3 scripts/check-offline-iso.py --profiles
```
Checks that every installation the ISO promises offline (all disk layouts, languages, hardware profiles) can be built from what is on the medium, and that every hardware profile evaluates with every graphics preset it can be combined with. Takes about 10 minutes, plus building the medium's content. A gap here only shows during the installation, after the disk has been erased.

It does not run `nixos-install`. Also install once in a VM **without any network card** (`-nic none`, what `install-vm --offline` uses): nix behaves differently there than with a card that has no internet.

### Automatic (Tag Push)
```bash
git tag -a v0.1.0 -m "VEXEL OS v0.1.0"
git push origin v0.1.0
```
- For a stable release, also move the `stable` branch to the tagged commit — installed systems update from it:
  ```bash
  git push origin v0.1.0^{commit}:refs/heads/stable
  ```
  Only fast-forward `stable` to commits that were released (or are release-ready hotfixes).
- Tags with a hyphen (e.g. `v0.1.0-rc1`) are automatically marked as **Pre-release** and do not overwrite `latest.json`.
- Stable tags (e.g. `v0.1.0`) also update `https://<R2_PUBLIC_URL>/latest.json` with version, URLs, file sizes, and SHA256 hashes.

### Manual (`workflow_dispatch`)
In GitHub → **Actions → Release VEXEL OS ISOs → Run workflow**, you can pick:
- `tag` (e.g. `v0.1.0-rc1`)
- `variants`: `offline` *(default, universal Live-ISO)*, `both`, or `online`
- `draft` / `prerelease` flags

---

## 4. Bucket Layout

```text
s3://<R2_BUCKET>/
├── latest.json
└── releases/
    └── v0.1.0/
        ├── vexel-os-v0.1.0-x86_64-linux.iso
        └── SHA256SUMS
```

> **Storage tip (R2 10 GB Free Tier):** One universal Live-ISO uses ~3.3 GiB, so 2 releases fit inside the 10 GB free tier simultaneously (egress/downloads are always free).
