# Custom APK Signing

Sunbird's Android browser patcher and `patcher` CLI support three signing modes:

1. **Sunbird's shared signing key (default):** signs with `crates/patcher/keys/` using APK Signature Schemes v2 and v3 with the rotation lineage from the earlier Valenced test key. Requires no setup and supports Sunbird's native in-app updater (loader updates, Discord updates, and launcher icon changes).
2. **Import an existing signing key (`.p12` / `.pfx`):** signs locally with your own PKCS#12 keystore, including keystores exported from Morphe Manager. Preserves the exact X.509 certificate chain bytes so Android allows in-place updates over an existing install signed with the same key.
3. **Generate a new signing key:** creates a reusable password-protected PKCS#12 keystore locally using OS/browser CSPRNG randomness (RSA 4096-bit via WebCrypto in the browser with pure-Rust fallback, or ECDSA P-256) and a self-signed X.509 v3 certificate valid for 100 years.

Custom signing never silently falls back to Sunbird's shared key if parsing, validation, or signing fails.

## Supported formats and algorithms

- **Container format:** PKCS#12 (`.p12`, `.pfx`), including Morphe Manager exports (`pbeWithSHAAnd3_KeyTripleDES_CBC` with SHA-1 MAC) and modern PBES2/HMAC-SHA256 stores (such as JDK `keytool` and OpenSSL 3/4 exports).
- **Not imported directly:** JKS, BKS, and PEM files are detected and rejected with guidance. Convert JKS keystores to PKCS#12 with:

  ```sh
  keytool -importkeystore -srckeystore old.jks -destkeystore sunbird.p12 -deststoretype PKCS12
  ```

- **Signing key algorithms:** RSA (1024-bit minimum for import; 2048-bit minimum for generation; 4096-bit default for generation) and ECDSA on NIST P-256 (`secp256r1`) and P-384 (`secp384r1`).
  - RSA up to 3072 bits uses APK Signature Scheme algorithm `0x0103` (RSASSA-PKCS1-v1_5 with SHA-256).
  - RSA over 3072 bits uses `0x0104` (RSASSA-PKCS1-v1_5 with SHA-512).
  - ECDSA P-256 and P-384 use `0x0201` (ECDSA with SHA-256).
- **Generated keystore export:** PKCS#12 encrypted with PBES2 (`PBKDF2-HMAC-SHA256` + `AES-256-CBC`), `HMAC-SHA256` integrity MAC, 10,000 iterations, and unencrypted public certificate bags for compatibility with OpenSSL 3/4 (without `-legacy`), JDK `keytool`, and BouncyCastle-based tools such as Morphe Manager.
- **APK signature schemes:** custom keys emit APK Signature Schemes v2 (with v3 stripping protection) and v3 (with no Sunbird rotation lineage). Stale v1 JAR signatures (`META-INF/MANIFEST.MF`, `*.SF`, `*.RSA`, `*.DSA`, `*.EC`, `SIG-*`, case-insensitive) and `stamp-cert-sha256` are stripped.

## Importing a Morphe `.p12` keystore

1. In Morphe Manager, open **Settings > System** and export your signing keystore (`Morphe.p12`).
2. Open [sunbird.tools/#android](https://sunbird.tools/#android) and expand **APK signing**.
3. Choose **Use my own signing key**, select your `.p12` file, and enter the keystore password (for Morphe Manager defaults this is usually `Morphe`).
4. Click **Unlock keystore**. If the keystore contains one compatible key it is selected automatically; otherwise pick the matching alias.
5. Verify the displayed SHA-256 certificate fingerprint matches your Morphe signing key, then patch and install the APK over your existing Discord install without uninstalling.

## Updating and backups

- Android only allows in-place updates when the package name, signing certificate, and version code (`>=` installed) match.
- **Back up your `.p12` file and password outside your browser.** Losing either prevents installing future updates without uninstalling Discord and losing local app data, login state, and settings.
- In the browser, **Remember encrypted keystore on this device** is opt-in (off by default). It stores only the original encrypted `.p12` bytes and public display metadata in IndexedDB, never your password or decrypted private key. Browser storage may be cleared by the OS or browser and is not a substitute for an offline backup.

## In-app updater compatibility

Sunbird's native Android in-app updater (`crates/runtime-mobile/src/loader.rs`, `discord_update.rs`, and `app_icon.rs`) checks `patcher::signed_by_sunbird` and refuses to replace APKs signed with another key.

- Private user-owned signing keys are never embedded in patched APKs.
- Consequently, APKs signed with a custom key (including Morphe-signed APKs) cannot currently use Sunbird's native in-app updater for loader updates, Discord updates, or launcher icon changes.
- To update a custom-signed installation, patch the newer build on [sunbird.tools](https://sunbird.tools/#android) using the same `.p12` keystore (or repatch in Morphe Manager when its patch release catches up).

## CLI usage

Generate a reusable PKCS#12 keystore:

```sh
SUNBIRD_KS_PASS='change-me-strong' patcher --generate-key my-key.p12 \
  --key-alg rsa4096 --key-alias sunbird --key-cn "Sunbird User" \
  --p12-pass-env SUNBIRD_KS_PASS
```

Patch and merge with a custom keystore (use `--p12-pass-env` or `--p12-pass-stdin` rather than putting passwords on the command line):

```sh
SUNBIRD_KS_PASS='change-me-strong' patcher --merge --out discord-sunbird.apk \
  --loader libphoenix-android-arm64.so \
  --p12 my-key.p12 --p12-pass-env SUNBIRD_KS_PASS \
  base.apk config.arm64_v8a.apk config.xxhdpi.apk config.en.apk
```

## Security and privacy

- Key parsing, generation, and APK signing run completely locally (in a browser Web Worker for the site, or locally in the CLI).
- Keystores, passwords, and private keys are never uploaded, logged, placed in URLs, or sent to analytics.
- Error messages omit passwords and key material.
- Temporary PKCS#8 and keystore byte buffers are zeroized where supported by Rust/JS APIs (`zeroize::Zeroizing` in Rust, `.fill(0)` in JS). Note that third-party dependency `p12-keystore` and JavaScript strings cannot be guaranteed zeroized in RAM before GC/drop.
- Keystore KDF work is bounded (`max_kdf_cost = 5_000_000`) to prevent browser hangs from crafted files.

## Troubleshooting signature conflicts

- **App not installed / package conflicts with an existing package:** the APK you are installing was signed with a different certificate than the installed app. Compare SHA-256 fingerprints with `apksigner verify --print-certs <apk>` or `keytool -list -v -keystore <file.p12>`. Make sure you imported the exact keystore and alias used for the installed build.
- **Signature verification fails when switching from Sunbird's shared key to a custom key (or vice versa):** Android requires uninstalling the existing app once when switching signing identities (or installing alongside Discord under a different package name).
- **Incorrect keystore password:** check capitalization and trailing spaces; Morphe Manager's default keystore password is usually `Morphe`.
