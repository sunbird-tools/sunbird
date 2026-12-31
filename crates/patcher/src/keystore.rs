//! PKCS#12 keystore inspection, loading, and generation for custom APK signing.
//!
//! Reads PKCS#12 (`.p12`, `.pfx`) archives including Morphe Manager exports
//! (`pbeWithSHAAnd3_KeyTripleDES_CBC` with SHA-1 MAC) and modern PBES2 stores
//! (PBKDF2/scrypt with AES-256-CBC and HMAC-SHA256). Certificates are kept in
//! their exact original DER bytes so Android treats updates signed with the
//! same key as compatible.

use std::{
   collections::HashSet,
   fmt::Write as _,
   str::FromStr,
   time::Duration,
};

use der::{
   DateTime,
   Decode,
   Encode,
   oid::ObjectIdentifier,
};
use p12_keystore::{
   Certificate,
   EncryptionAlgorithm,
   KeyStore,
   KeyStoreEntry,
   MacAlgorithm,
   Pkcs12Archive,
   Pkcs12Limits,
   PrivateKey,
   PrivateKeyChain,
   error::Error as P12Error,
};
use pkcs8::{
   DecodePrivateKey,
   EncodePrivateKey,
   EncodePublicKey,
};
use rsa::{
   pkcs1v15::SigningKey as RsaSigningKey,
   traits::PublicKeyParts,
};
use serde::Serialize;
use sha1::Sha1;
use sha2::{
   Digest,
   Sha256,
};
use spki::SubjectPublicKeyInfoOwned;
use x509_cert::{
   Certificate as X509CertOwned,
   TbsCertificate,
   builder::{
      Builder,
      CertificateBuilder,
      profile::BuilderProfile,
   },
   ext::{
      Extension,
      ToExtension,
      pkix::{
         AuthorityKeyIdentifier,
         BasicConstraints,
         KeyUsage,
         KeyUsages,
         SubjectKeyIdentifier,
      },
   },
   name::Name,
   serial_number::SerialNumber,
   time::{
      Time,
      Validity,
   },
};
use x509_parser::prelude::{
   ASN1Time,
   FromDer,
   X509Certificate,
};
use zeroize::Zeroizing;

use crate::{
   Error,
   sign::{
      CustomSigningKey,
      PrivateMaterial,
      SignatureScheme,
      SigningCredentials,
      rsa_scheme,
   },
};

const OID_RSA: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.113549.1.1.1");
const OID_EC_PUBLIC_KEY: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.2.1");
const OID_P256: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.2.840.10045.3.1.7");
const OID_P384: ObjectIdentifier = ObjectIdentifier::new_unwrap("1.3.132.0.34");

const MIN_RSA_BITS: usize = 1024;
const MIN_PASSWORD_LEN: usize = 6;
const MAX_CN_CHARS: usize = 64;
const MAX_ALIAS_CHARS: usize = 64;
/// 100 years validity, matching Sunbird's own signing certificate and exceeding
/// Android's 25-year recommendation.
const CERT_VALIDITY_SECS: u64 = 100 * 365 * 86_400;
/// One day backdated `notBefore` avoids spurious failures on slightly skewed
/// device clocks.
const CLOCK_SKEW_SECS: u64 = 86_400;
/// Matches keytool and Morphe Manager defaults for fast mobile export/import.
const PKCS12_ITERATIONS: u32 = 10_000;
/// Conservative KDF cost cap to avoid hanging browsers on crafted keystores.
const MAX_KDF_COST: u64 = 5_000_000;
const JKS_MAGIC: &[u8] = &[0xFE, 0xED, 0xFE, 0xED];
const PEM_PREFIX: &[u8] = b"-----BEGIN ";

/// Public metadata describing a single signing entry inside a keystore.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyAliasInfo {
   pub alias:              String,
   pub subject:            String,
   pub issuer:             String,
   pub sha256_fingerprint: String,
   pub algorithm:          String,
   pub not_before:         String,
   pub not_after:          String,
   pub expired:            bool,
   pub chain_len:          usize,
   pub compatible:         bool,
   pub issue:              Option<String>,
}

/// Summary of all candidate key entries found in a PKCS#12 keystore.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KeystoreInspection {
   pub aliases:        Vec<KeyAliasInfo>,
   pub selected_alias: Option<String>,
}

/// Supported key algorithms for generating a new reusable signing keystore.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyAlgorithm {
   #[default]
   Rsa4096,
   Rsa2048,
   EcdsaP256,
}

impl FromStr for KeyAlgorithm {
   type Err = Error;

   fn from_str(value: &str) -> Result<Self, Self::Err> {
      match value.trim().to_ascii_lowercase().as_str() {
         "rsa4096" | "rsa-4096" => Ok(Self::Rsa4096),
         "rsa2048" | "rsa-2048" => Ok(Self::Rsa2048),
         "p256" | "ec-p256" | "ecdsa-p256" | "secp256r1" => Ok(Self::EcdsaP256),
         other => {
            Err(Error::Key(format!(
               "unsupported key algorithm {other}, expected rsa4096, rsa2048 or p256"
            )))
         },
      }
   }
}

/// A newly generated password-protected PKCS#12 keystore and its public info.
#[derive(Clone, Debug)]
pub struct GeneratedKeystore {
   pub p12:  Vec<u8>,
   pub info: KeyAliasInfo,
}

struct ParsedIdentity {
   info:   KeyAliasInfo,
   custom: Option<CustomSigningKey>,
}

/// Inspects a PKCS#12 (`.p12` / `.pfx`) keystore without exposing key material.
pub fn inspect_pkcs12(
   data: &[u8],
   password: &str,
   now_unix_secs: Option<u64>,
) -> Result<KeystoreInspection, Error> {
   let entries = parse_identities(data, password, now_unix_secs)?;
   let compatible = entries
      .iter()
      .filter(|entry| entry.info.compatible)
      .collect::<Vec<_>>();
   let selected_alias = match compatible[..] {
      [only] => Some(only.info.alias.clone()),
      _ => None,
   };
   Ok(KeystoreInspection {
      aliases: entries.into_iter().map(|entry| entry.info).collect(),
      selected_alias,
   })
}

/// Parses and validates a signing identity from a PKCS#12 keystore.
///
/// When `alias` is `None`, the sole compatible key entry is selected
/// automatically; multiple compatible entries produce an error asking the
/// caller to choose an alias.
pub fn load_pkcs12(
   data: &[u8],
   password: &str,
   alias: Option<&str>,
   now_unix_secs: Option<u64>,
) -> Result<(SigningCredentials, KeyAliasInfo), Error> {
   let mut entries = parse_identities(data, password, now_unix_secs)?;
   let index = match alias.map(str::trim).filter(|value| !value.is_empty()) {
      Some(wanted) => {
         entries
            .iter()
            .position(|entry| entry.info.alias == wanted)
            .or_else(|| {
               entries
                  .iter()
                  .position(|entry| entry.info.alias.eq_ignore_ascii_case(wanted))
            })
            .ok_or_else(|| Error::Key(format!("alias {wanted:?} was not found in the keystore")))?
      },
      None => {
         let compatible = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| entry.info.compatible)
            .map(|(index, _)| index)
            .collect::<Vec<_>>();
         match compatible[..] {
            [only] => only,
            [] => {
               let reason = entries
                  .iter()
                  .find_map(|entry| entry.info.issue.as_deref())
                  .unwrap_or("no compatible signing key found in the keystore");
               return Err(Error::Key(reason.to_owned()));
            },
            _ => {
               return Err(Error::Key(
                  "keystore contains multiple compatible signing keys; select an alias".into(),
               ));
            },
         }
      },
   };

   let chosen = entries.swap_remove(index);
   let Some(custom) = chosen.custom else {
      let reason = chosen
         .info
         .issue
         .as_deref()
         .unwrap_or("selected key entry cannot be used for APK signing");
      return Err(Error::Key(reason.to_owned()));
   };
   Ok((SigningCredentials::custom(custom), chosen.info))
}

/// Builds a self-signed X.509 v3 certificate and password-protected PKCS#12
/// keystore around an existing PKCS#8 DER private key (RSA >= 2048 bits, P-256,
/// or P-384). Useful when WebCrypto generates the key pair off-WASM for speed.
pub fn create_pkcs12_from_pkcs8(
   pkcs8_der: &[u8],
   password: &str,
   alias: &str,
   common_name: &str,
   now_unix_secs: u64,
) -> Result<GeneratedKeystore, Error> {
   let password = validate_password(password)?;
   let alias = sanitize_label(alias, "sunbird", MAX_ALIAS_CHARS);
   let common_name = sanitize_label(common_name, "Sunbird User", MAX_CN_CHARS);
   let key_der = Zeroizing::new(pkcs8_der.to_vec());

   let (material, spki_der, algorithm_label) = decode_private_key(&key_der)?;
   if let PrivateMaterial::Rsa(ref rsa_key) = material
      && rsa_key.size() * 8 < 2048
   {
      return Err(Error::Key(
         "generated RSA keys must be at least 2048 bits".into(),
      ));
   }

   let cert_der = build_self_signed_cert(&material, &spki_der, &common_name, now_unix_secs)?;
   let p12 = write_pkcs12(&key_der, &cert_der, &alias, password)?;
   let info = cert_info_from_der(
      &alias,
      &cert_der,
      1,
      algorithm_label,
      Some(now_unix_secs),
      true,
      None,
   )?;
   Ok(GeneratedKeystore { p12, info })
}

/// Generates a new signing key pair using the OS/browser CSPRNG and exports a
/// password-protected PKCS#12 keystore.
pub fn generate_pkcs12(
   algorithm: KeyAlgorithm,
   password: &str,
   alias: &str,
   common_name: &str,
   now_unix_secs: u64,
) -> Result<GeneratedKeystore, Error> {
   let _ = validate_password(password)?;
   let pkcs8_der = match algorithm {
      KeyAlgorithm::Rsa4096 => {
         let mut rng = OsRng;
         let key = rsa::PrivateKey::new(&mut rng, 4096)
            .map_err(|source| Error::Key(format!("RSA-4096 key generation failed: {source}")))?;
         let doc = key
            .to_pkcs8_der()
            .map_err(|source| Error::Key(format!("encoding private key: {source}")))?;
         Zeroizing::new(doc.as_bytes().to_vec())
      },
      KeyAlgorithm::Rsa2048 => {
         let mut rng = OsRng;
         let key = rsa::PrivateKey::new(&mut rng, 2048)
            .map_err(|source| Error::Key(format!("RSA-2048 key generation failed: {source}")))?;
         let doc = key
            .to_pkcs8_der()
            .map_err(|source| Error::Key(format!("encoding private key: {source}")))?;
         Zeroizing::new(doc.as_bytes().to_vec())
      },
      KeyAlgorithm::EcdsaP256 => {
         let mut secret = Zeroizing::new([0u8; 32]);
         getrandom::fill(&mut *secret)
            .map_err(|source| Error::Key(format!("CSPRNG failed: {source}")))?;
         let key = p256::ecdsa::SigningKey::from_bytes((&*secret).into())
            .map_err(|source| Error::Key(format!("P-256 key generation failed: {source}")))?;
         let doc = key
            .to_pkcs8_der()
            .map_err(|source| Error::Key(format!("encoding private key: {source}")))?;
         Zeroizing::new(doc.as_bytes().to_vec())
      },
   };
   create_pkcs12_from_pkcs8(&pkcs8_der, password, alias, common_name, now_unix_secs)
}

/// Formats an uppercase colon-separated SHA-256 fingerprint matching `keytool`
/// and `apksigner`.
#[must_use]
pub fn sha256_fingerprint(der: &[u8]) -> String {
   let digest = Sha256::digest(der);
   let mut out = String::with_capacity(digest.len() * 3 - 1);
   for (index, byte) in digest.iter().enumerate() {
      if index > 0 {
         out.push(':');
      }
      let _ = write!(out, "{byte:02X}");
   }
   out
}

fn validate_password(password: &str) -> Result<&str, Error> {
   if password.chars().count() < MIN_PASSWORD_LEN {
      return Err(Error::Key(format!(
         "keystore password must be at least {MIN_PASSWORD_LEN} characters"
      )));
   }
   Ok(password)
}

fn sanitize_label(value: &str, default: &str, max_chars: usize) -> String {
   let cleaned = value
      .chars()
      .filter(|ch| {
         !ch.is_control()
            && !matches!(ch, ',' | '+' | '"' | '\\' | '<' | '>' | ';' | '=')
      })
      .collect::<String>();
   let trimmed = cleaned.trim();
   let chosen = if trimmed.is_empty() {
      default
   } else {
      trimmed
   };
   chosen.chars().take(max_chars).collect()
}

fn detect_non_pkcs12(data: &[u8]) -> Option<&'static str> {
   if data.is_empty() {
      return Some("the keystore file is empty");
   }
   if data.starts_with(JKS_MAGIC) {
      return Some(
         "this is a JKS keystore; convert it to PKCS#12 (.p12) with keytool -importkeystore",
      );
   }
   if data.starts_with(PEM_PREFIX) {
      return Some("PEM files are not supported directly; import a PKCS#12 (.p12 or .pfx) file");
   }
   if data.len() >= 4 && data[0..3] == [0, 0, 0] && matches!(data[3], 1 | 2) {
      return Some("this is a BKS keystore; export it as PKCS#12 (.p12) from Morphe Manager");
   }
   None
}

fn map_p12_error(error: &P12Error, has_password: bool) -> Error {
   match error {
      P12Error::MacError(_) => Error::Key("incorrect keystore password".into()),
      P12Error::UnpadError | P12Error::Pkcs5Error(_) => {
         if has_password {
            Error::Key("incorrect keystore password or corrupted keystore".into())
         } else {
            Error::Key("this keystore requires a password".into())
         }
      },
      P12Error::UnsupportedEncryptionScheme => {
         Error::Key("unsupported PKCS#12 encryption algorithm".into())
      },
      P12Error::UnsupportedMacAlgorithm => Error::Key("unsupported PKCS#12 MAC algorithm".into()),
      P12Error::UnsupportedContentType | P12Error::UnsupportedCertificateType => {
         Error::Key("unsupported PKCS#12 content or certificate format".into())
      },
      P12Error::InvalidParameters => {
         Error::Key("keystore encryption parameters are invalid or exceed safety limits".into())
      },
      P12Error::DerError(_)
      | P12Error::InvalidVersion
      | P12Error::InvalidData
      | P12Error::InvalidLength
      | P12Error::X509Error(_)
      | P12Error::IoError(_) => Error::Key("corrupted or unrecognized PKCS#12 keystore".into()),
      P12Error::InvalidPrivateKey => Error::Key("keystore contains an invalid private key".into()),
   }
}

fn parse_identities(
   data: &[u8],
   password: &str,
   now_unix_secs: Option<u64>,
) -> Result<Vec<ParsedIdentity>, Error> {
   if let Some(reason) = detect_non_pkcs12(data) {
      return Err(Error::Key(reason.into()));
   }
   let limits = Pkcs12Limits::default().max_kdf_cost(MAX_KDF_COST);
   let archive = Pkcs12Archive::from_pkcs12_with_limits(data, password, &limits)
      .map_err(|err| map_p12_error(&err, !password.is_empty()))?;

   if archive.keys.is_empty() {
      return Err(Error::Key(
         "keystore contains no private key (certificate-only truststores cannot sign APKs)".into(),
      ));
   }

   let mut used_aliases = HashSet::new();
   let mut out = Vec::with_capacity(archive.keys.len());

   for key_bag in &archive.keys {
      let key_der = Zeroizing::new(key_bag.key.as_der().to_vec());
      let decoded = decode_private_key(&key_der);

      // Prefer standard localKeyId linking (used by Morphe, keytool, OpenSSL),
      // falling back to exact SPKI match when a keystore omits localKeyId.
      let by_id = key_bag.local_key_id.as_ref().and_then(|id| {
         archive.certs.iter().find(|cert| {
            cert
               .local_key_id
               .as_deref()
               .is_some_and(|cert_id| cert_id == id.as_ref())
         })
      });
      let by_spki = decoded.as_ref().ok().and_then(|(_, spki_der, _)| {
         archive.certs.iter().find(|cert| {
            X509Certificate::from_der(cert.cert.as_der())
               .is_ok_and(|(_, parsed)| parsed.public_key().raw == spki_der.as_slice())
         })
      });
      let leaf_bag = by_id.or(by_spki);

      let raw_alias = key_bag
         .friendly_name
         .as_deref()
         .or_else(|| leaf_bag.and_then(|cert| cert.friendly_name.as_deref()))
         .map(str::trim)
         .filter(|name| !name.is_empty())
         .map(ToOwned::to_owned)
         .unwrap_or_else(|| {
            key_bag
               .local_key_id
               .as_ref()
               .map(|id| hex_lower(id.as_ref()))
               .or_else(|| leaf_bag.map(|cert| cert.cert.subject().to_owned()))
               .unwrap_or_else(|| "key".to_owned())
         });
      let alias = unique_alias(raw_alias, &mut used_aliases);

      let Some(leaf_bag) = leaf_bag else {
         let alg = decoded
            .as_ref()
            .map_or_else(|_| "unknown".to_owned(), |(_, _, label)| label.clone());
         out.push(ParsedIdentity {
            info:   KeyAliasInfo {
               alias,
               subject: String::new(),
               issuer: String::new(),
               sha256_fingerprint: String::new(),
               algorithm: alg,
               not_before: String::new(),
               not_after: String::new(),
               expired: false,
               chain_len: 0,
               compatible: false,
               issue: Some("no matching certificate found for this private key".into()),
            },
            custom: None,
         });
         continue;
      };

      let chain = build_cert_chain(leaf_bag.cert.as_der(), &archive.certs);
      let chain_len = chain.len();
      let leaf_der = &chain[0];

      match decoded {
         Err(err) => {
            let alg = key_bag.key.oid().to_string();
            let info = cert_info_from_der(
               &alias,
               leaf_der,
               chain_len,
               format!("unsupported ({alg})"),
               now_unix_secs,
               false,
               Some(err.to_string().trim_start_matches("signing key: ").to_owned()),
            )?;
            out.push(ParsedIdentity { info, custom: None });
         },
         Ok((material, spki_der, alg_label)) => {
            let (_, parsed) = X509Certificate::from_der(leaf_der)
               .map_err(|_| Error::Key("corrupted X.509 certificate in keystore".into()))?;
            if parsed.public_key().raw != spki_der.as_slice() {
               let info = cert_info_from_der(
                  &alias,
                  leaf_der,
                  chain_len,
                  alg_label,
                  now_unix_secs,
                  false,
                  Some("private key does not match its certificate".into()),
               )?;
               out.push(ParsedIdentity { info, custom: None });
               continue;
            }
            let scheme = scheme_for(&material);
            let info = cert_info_from_der(
               &alias,
               leaf_der,
               chain_len,
               alg_label,
               now_unix_secs,
               true,
               None,
            )?;
            out.push(ParsedIdentity {
               info,
               custom: Some(CustomSigningKey::new(material, chain, spki_der, scheme)),
            });
         },
      }
   }

   Ok(out)
}

fn unique_alias(base: String, used: &mut HashSet<String>) -> String {
   if used.insert(base.clone()) {
      return base;
   }
   let mut suffix = 2usize;
   loop {
      let candidate = format!("{base}#{suffix}");
      if used.insert(candidate.clone()) {
         return candidate;
      }
      suffix += 1;
   }
}

fn hex_lower(bytes: &[u8]) -> String {
   let mut out = String::with_capacity(bytes.len() * 2);
   for byte in bytes {
      let _ = write!(out, "{byte:02x}");
   }
   out
}

fn build_cert_chain(leaf_der: &[u8], certs: &[p12_keystore::CertificateBag]) -> Vec<Vec<u8>> {
   let mut chain = vec![leaf_der.to_vec()];
   let Ok((_, leaf)) = X509Certificate::from_der(leaf_der) else {
      return chain;
   };
   let leaf_subject = leaf.subject().as_raw().to_vec();
   let mut current = leaf;
   loop {
      if current.issuer() == current.subject() {
         break;
      }
      let next = certs.iter().find(|bag| {
         !bag.trusted
            && X509Certificate::from_der(bag.cert.as_der())
               .is_ok_and(|(_, cert)| cert.subject() == current.issuer())
      });
      let Some(next) = next else {
         break;
      };
      if chain.iter().any(|seen| seen.as_slice() == next.cert.as_der()) {
         break;
      }
      let Ok((_, parsed_next)) = X509Certificate::from_der(next.cert.as_der()) else {
         break;
      };
      if parsed_next.subject().as_raw() == leaf_subject.as_slice() {
         break;
      }
      chain.push(next.cert.as_der().to_vec());
      current = parsed_next;
   }
   chain
}

fn decode_private_key(pkcs8_der: &[u8]) -> Result<(PrivateMaterial, Vec<u8>, String), Error> {
   let info = pkcs8::PrivateKeyInfoRef::try_from(pkcs8_der)
      .map_err(|_| Error::Key("private key is not valid PKCS#8 DER".into()))?;
   match info.algorithm.oid {
      OID_RSA => {
         let key = rsa::PrivateKey::from_pkcs8_der(pkcs8_der)
            .map_err(|source| Error::Key(format!("invalid RSA private key: {source}")))?;
         let bits = key.size() * 8;
         if bits < MIN_RSA_BITS {
            return Err(Error::Key(format!(
               "RSA key is {bits} bits; minimum supported size is {MIN_RSA_BITS} bits"
            )));
         }
         let spki = key
            .to_public_key()
            .to_public_key_der()
            .map_err(|source| Error::Key(format!("encoding RSA public key: {source}")))?
            .into_vec();
         Ok((PrivateMaterial::Rsa(key), spki, format!("RSA-{bits}")))
      },
      OID_EC_PUBLIC_KEY => {
         let curve = info
            .algorithm
            .parameters_oid()
            .map_err(|_| Error::Key("EC private key is missing its curve OID".into()))?;
         match curve {
            OID_P256 => {
               let key = p256::ecdsa::SigningKey::from_pkcs8_der(pkcs8_der)
                  .map_err(|source| Error::Key(format!("invalid P-256 private key: {source}")))?;
               let spki = key
                  .verifying_key()
                  .to_public_key_der()
                  .map_err(|source| Error::Key(format!("encoding P-256 public key: {source}")))?
                  .into_vec();
               Ok((PrivateMaterial::P256(key), spki, "EC-P256".into()))
            },
            OID_P384 => {
               let key = p384::ecdsa::SigningKey::from_pkcs8_der(pkcs8_der)
                  .map_err(|source| Error::Key(format!("invalid P-384 private key: {source}")))?;
               let spki = key
                  .verifying_key()
                  .to_public_key_der()
                  .map_err(|source| Error::Key(format!("encoding P-384 public key: {source}")))?
                  .into_vec();
               Ok((PrivateMaterial::P384(key), spki, "EC-P384".into()))
            },
            other => {
               Err(Error::Key(format!(
                  "unsupported elliptic curve {other} (supported: P-256, P-384)"
               )))
            },
         }
      },
      other => {
         Err(Error::Key(format!(
            "unsupported signing key algorithm {other} (supported: RSA, EC P-256, EC P-384)"
         )))
      },
   }
}

fn scheme_for(material: &PrivateMaterial) -> SignatureScheme {
   match material {
      PrivateMaterial::Rsa(key) => rsa_scheme(key),
      PrivateMaterial::P256(_) | PrivateMaterial::P384(_) => SignatureScheme::EcdsaSha256,
   }
}

fn cert_info_from_der(
   alias: &str,
   cert_der: &[u8],
   chain_len: usize,
   algorithm: String,
   now_unix_secs: Option<u64>,
   compatible: bool,
   issue: Option<String>,
) -> Result<KeyAliasInfo, Error> {
   let (_, cert) = X509Certificate::from_der(cert_der)
      .map_err(|_| Error::Key("corrupted X.509 certificate in keystore".into()))?;
   let validity = cert.validity();
   let expired = now_unix_secs.is_some_and(|now| {
      i64::try_from(now).is_ok_and(|now_i64| {
         let not_after = validity.not_after.timestamp();
         let not_before = validity.not_before.timestamp();
         now_i64 > not_after || now_i64 < not_before
      })
   });
   Ok(KeyAliasInfo {
      alias: alias.to_owned(),
      subject: cert.subject().to_string(),
      issuer: cert.issuer().to_string(),
      sha256_fingerprint: sha256_fingerprint(cert_der),
      algorithm,
      not_before: format_asn1_date(validity.not_before),
      not_after: format_asn1_date(validity.not_after),
      expired,
      chain_len,
      compatible,
      issue,
   })
}

fn format_asn1_date(time: ASN1Time) -> String {
   let dt = time.to_datetime();
   format!(
      "{:04}-{:02}-{:02}",
      dt.year(),
      u8::from(dt.month()),
      dt.day()
   )
}

/// Self-signed X.509 v3 profile matching Sunbird's own `phoenix.der`
/// extensions plus `KeyUsage::DigitalSignature` for code signing.
struct SelfSignedProfile(Name);

impl BuilderProfile for SelfSignedProfile {
   fn get_issuer(&self, subject: &Name) -> Name {
      subject.clone()
   }

   fn get_subject(&self) -> Name {
      self.0.clone()
   }

   fn build_extensions(
      &self,
      spk: spki::SubjectPublicKeyInfoRef<'_>,
      _issuer_spk: spki::SubjectPublicKeyInfoRef<'_>,
      tbs: &TbsCertificate,
   ) -> x509_cert::builder::Result<Vec<Extension>> {
      let ski = SubjectKeyIdentifier::try_from(spk)?;
      Ok(vec![
         AuthorityKeyIdentifier {
            key_identifier: Some(ski.0.clone()),
            ..Default::default()
         }
         .to_extension(tbs.subject(), &[])?,
         BasicConstraints {
            ca:                  true,
            path_len_constraint: None,
         }
         .to_extension(tbs.subject(), &[])?,
         KeyUsage(KeyUsages::DigitalSignature | KeyUsages::KeyCertSign | KeyUsages::CRLSign)
            .to_extension(tbs.subject(), &[])?,
         ski.to_extension(tbs.subject(), &[])?,
      ])
   }
}

fn unix_to_x509_time(secs: u64) -> Result<Time, Error> {
   let dt = DateTime::from_unix_duration(Duration::from_secs(secs))
      .map_err(|source| Error::Key(format!("invalid certificate timestamp: {source}")))?;
   Time::try_from(dt)
      .map_err(|source| Error::Key(format!("invalid certificate timestamp: {source}")))
}

fn build_self_signed_cert(
   material: &PrivateMaterial,
   spki_der: &[u8],
   common_name: &str,
   now_unix_secs: u64,
) -> Result<Vec<u8>, Error> {
   let mut serial_bytes = [0u8; 16];
   getrandom::fill(&mut serial_bytes)
      .map_err(|source| Error::Key(format!("CSPRNG failed: {source}")))?;
   serial_bytes[0] &= 0x7F;
   if serial_bytes.iter().all(|&b| b == 0) {
      serial_bytes[15] = 1;
   }
   let serial = SerialNumber::new(&serial_bytes)
      .map_err(|source| Error::Key(format!("certificate serial number: {source}")))?;

   let not_before = unix_to_x509_time(now_unix_secs.saturating_sub(CLOCK_SKEW_SECS))?;
   let not_after = unix_to_x509_time(now_unix_secs.saturating_add(CERT_VALIDITY_SECS))?;
   let validity = Validity::new(not_before, not_after);
   let subject = Name::from_str(&format!("CN={common_name}"))
      .map_err(|source| Error::Key(format!("invalid certificate name: {source}")))?;
   let spki = SubjectPublicKeyInfoOwned::from_der(spki_der)
      .map_err(|source| Error::Key(format!("invalid public key DER: {source}")))?;

   let cert: X509CertOwned = match material {
      PrivateMaterial::Rsa(key) => {
         let signer = RsaSigningKey::<Sha256>::new(key.clone());
         let builder = CertificateBuilder::new(SelfSignedProfile(subject), serial, validity, spki)
            .map_err(|source| Error::Key(format!("certificate builder: {source}")))?;
         builder
            .build(&signer)
            .map_err(|source| Error::Key(format!("signing certificate: {source}")))?
      },
      PrivateMaterial::P256(key) => {
         let builder = CertificateBuilder::new(SelfSignedProfile(subject), serial, validity, spki)
            .map_err(|source| Error::Key(format!("certificate builder: {source}")))?;
         builder
            .build::<_, p256::ecdsa::DerSignature>(key)
            .map_err(|source| Error::Key(format!("signing certificate: {source}")))?
      },
      PrivateMaterial::P384(key) => {
         let builder = CertificateBuilder::new(SelfSignedProfile(subject), serial, validity, spki)
            .map_err(|source| Error::Key(format!("certificate builder: {source}")))?;
         builder
            .build::<_, p384::ecdsa::DerSignature>(key)
            .map_err(|source| Error::Key(format!("signing certificate: {source}")))?
      },
   };

   cert
      .to_der()
      .map_err(|source| Error::Key(format!("encoding certificate: {source}")))
}

fn write_pkcs12(
   pkcs8_der: &[u8],
   cert_der: &[u8],
   alias: &str,
   password: &str,
) -> Result<Vec<u8>, Error> {
   let cert = Certificate::from_der(cert_der)
      .map_err(|source| Error::Key(format!("reading generated certificate: {source}")))?;
   let private_key = PrivateKey::from_der(pkcs8_der)
      .map_err(|source| Error::Key(format!("reading generated private key: {source}")))?;
   let key_id = X509Certificate::from_der(cert_der).map_or_else(
      |_| Sha1::digest(cert_der).to_vec(),
      |(_, parsed)| Sha1::digest(parsed.public_key().subject_public_key.as_ref()).to_vec(),
   );
   let mut store = KeyStore::new();
   store.add_entry(
      alias,
      KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(key_id, private_key, [cert])),
   );
   store
      .writer(password)
      .encryption_algorithm(EncryptionAlgorithm::PbeWithHmacSha256AndAes256)
      .encryption_iterations(PKCS12_ITERATIONS)
      .mac_algorithm(MacAlgorithm::HmacSha256)
      .mac_iterations(PKCS12_ITERATIONS)
      .write()
      .map_err(|source| Error::Key(format!("writing PKCS#12 keystore: {source}")))
}

/// Minimal `rand_core::TryCryptoRng` adapter over `getrandom::fill` so RSA key
/// generation works identically on native targets and `wasm32-unknown-unknown`.
struct OsRng;

impl rsa::rand_core::TryRng for OsRng {
   type Error = getrandom::Error;

   fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
      let mut bytes = [0u8; 4];
      getrandom::fill(&mut bytes)?;
      Ok(u32::from_le_bytes(bytes))
   }

   fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
      let mut bytes = [0u8; 8];
      getrandom::fill(&mut bytes)?;
      Ok(u64::from_le_bytes(bytes))
   }

   fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Self::Error> {
      getrandom::fill(dst)
   }
}

impl rsa::rand_core::TryCryptoRng for OsRng {}

#[cfg(test)]
mod tests {
   use std::borrow::Cow;

   use super::*;
   use crate::{
      sign,
      zip::{
         self,
         Entry,
         Writer,
      },
   };

   const TEST_NOW: u64 = 1_798_500_000;
   const TEST_PASS: &str = "correct-horse-battery";

   fn sample_apk(credentials: &SigningCredentials) -> Vec<u8> {
      let mut manifest = vec![0x03, 0x00, 0x08, 0x00, 0x08, 0x00, 0x00, 0x00];
      manifest.resize(64, 0);
      let entries = vec![
         Entry::stored("AndroidManifest.xml".to_owned(), manifest).unwrap(),
         Entry::stored("classes.dex".to_owned(), vec![1u8; 4096]).unwrap(),
         Entry::stored("lib/arm64-v8a/libtest.so".to_owned(), vec![2u8; 2048]).unwrap(),
      ];
      let mut archive = zip::write(entries).unwrap();
      sign::sign_with(&mut archive, credentials).unwrap();
      archive
         .parts
         .into_iter()
         .flat_map(Cow::into_owned)
         .collect()
   }

   fn sample_apk_streamed(credentials: &SigningCredentials) -> Vec<u8> {
      let mut manifest = vec![0x03, 0x00, 0x08, 0x00, 0x08, 0x00, 0x00, 0x00];
      manifest.resize(64, 0);
      let items = vec![
         ("AndroidManifest.xml", manifest),
         ("classes.dex", vec![1u8; 4096]),
         ("lib/arm64-v8a/libtest.so", vec![2u8; 2048]),
      ];
      let mut writer = Writer::default();
      let mut signer = sign::Signer::with_credentials(credentials).unwrap();
      let mut out = Vec::new();
      for (name, data) in &items {
         let entry = Entry::stored((*name).to_owned(), &data[..]).unwrap();
         let local = writer
            .local(&entry.name, entry.method, entry.crc, entry.size, entry.raw.len())
            .unwrap();
         signer.update(&local).unwrap();
         out.extend_from_slice(&local);
         signer.update(&entry.raw).unwrap();
         out.extend_from_slice(&entry.raw);
      }
      let entries_len = out.len();
      let [central, mut end] = writer.finish().unwrap();
      let block = signer.finish(entries_len, &central, &mut end).unwrap();
      out.extend_from_slice(&block);
      out.extend_from_slice(&central);
      out.extend_from_slice(&end);
      out
   }

   fn make_morphe_style_p12(alias: &str, password: &str) -> (Vec<u8>, KeyAliasInfo) {
      let generated =
         generate_pkcs12(KeyAlgorithm::Rsa2048, password, alias, "Morphe", TEST_NOW).unwrap();
      let archive = Pkcs12Archive::from_pkcs12(&generated.p12, password).unwrap();
      let mut store = KeyStore::new();
      let key_bag = &archive.keys[0];
      let cert_bag = &archive.certs[0];
      store.add_entry(
         alias,
         KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(
            key_bag.local_key_id.clone().unwrap(),
            key_bag.key.clone(),
            [cert_bag.cert.clone()],
         )),
      );
      let p12 = store
         .writer(password)
         .encryption_algorithm(EncryptionAlgorithm::PbeWithShaAnd3KeyTripleDesCbc)
         .encryption_iterations(10_000)
         .mac_algorithm(MacAlgorithm::HmacSha1)
         .mac_iterations(10_000)
         .write()
         .unwrap();
      (p12, generated.info)
   }

   #[test]
   fn generated_p256_and_rsa_round_trip_and_sign_consistently() {
      for alg in [KeyAlgorithm::EcdsaP256, KeyAlgorithm::Rsa2048] {
         let generated = generate_pkcs12(alg, TEST_PASS, "sunbird", "Test User", TEST_NOW).unwrap();
         let inspection = inspect_pkcs12(&generated.p12, TEST_PASS, Some(TEST_NOW)).unwrap();
         assert_eq!(inspection.selected_alias.as_deref(), Some("sunbird"));
         assert_eq!(inspection.aliases.len(), 1);
         assert!(inspection.aliases[0].compatible);
         assert!(!inspection.aliases[0].expired);
         assert_eq!(
            inspection.aliases[0].sha256_fingerprint,
            generated.info.sha256_fingerprint
         );

         let (creds, info) = load_pkcs12(&generated.p12, TEST_PASS, None, Some(TEST_NOW)).unwrap();
         assert_eq!(info.sha256_fingerprint, generated.info.sha256_fingerprint);

         let batch = sample_apk(&creds);
         let streamed = sample_apk_streamed(&creds);
         assert_eq!(batch, streamed);
         assert!(!sign::by_phoenix(&batch).unwrap());
      }
   }

   #[test]
   fn morphe_style_3des_sha1_p12_loads_and_preserves_fingerprint() {
      let (p12, expected) = make_morphe_style_p12("Morphe", "Morphe");
      let inspection = inspect_pkcs12(&p12, "Morphe", Some(TEST_NOW)).unwrap();
      assert_eq!(inspection.selected_alias.as_deref(), Some("Morphe"));
      assert_eq!(
         inspection.aliases[0].sha256_fingerprint,
         expected.sha256_fingerprint
      );

      // Case-insensitive alias lookup matches Morphe Manager behavior.
      let (creds, info) = load_pkcs12(&p12, "Morphe", Some("morphe"), Some(TEST_NOW)).unwrap();
      assert_eq!(info.alias, "Morphe");
      let apk = sample_apk(&creds);
      assert!(!sign::by_phoenix(&apk).unwrap());
   }

   #[test]
   fn rejects_wrong_password_without_leaking_secret() {
      let generated =
         generate_pkcs12(KeyAlgorithm::EcdsaP256, TEST_PASS, "sunbird", "Test", TEST_NOW).unwrap();
      let wrong = "my-secret-wrong-pass";
      let err = inspect_pkcs12(&generated.p12, wrong, Some(TEST_NOW))
         .unwrap_err()
         .to_string();
      assert!(err.to_ascii_lowercase().contains("password"), "got: {err}");
      assert!(!err.contains(wrong));
      assert!(!err.contains(TEST_PASS));
   }

   #[test]
   fn rejects_corrupted_empty_jks_pem_and_truststore() {
      let empty = inspect_pkcs12(&[], TEST_PASS, None).unwrap_err().to_string();
      assert!(empty.contains("empty"));

      let jks = inspect_pkcs12(&[0xFE, 0xED, 0xFE, 0xED, 0, 0, 0, 2], TEST_PASS, None)
         .unwrap_err()
         .to_string();
      assert!(jks.contains("JKS"));

      let pem = inspect_pkcs12(b"-----BEGIN PRIVATE KEY-----\n", TEST_PASS, None)
         .unwrap_err()
         .to_string();
      assert!(pem.contains("PEM"));

      let bks = inspect_pkcs12(&[0, 0, 0, 2, 0, 0], TEST_PASS, None)
         .unwrap_err()
         .to_string();
      assert!(bks.contains("BKS"));

      let corrupt = inspect_pkcs12(&[0x30, 0x82, 0x00, 0x04, 0x01, 0x02], TEST_PASS, None)
         .unwrap_err()
         .to_string();
      assert!(corrupt.to_ascii_lowercase().contains("corrupted"));

      // Certificate-only truststore has no private key.
      let generated =
         generate_pkcs12(KeyAlgorithm::EcdsaP256, TEST_PASS, "only", "Test", TEST_NOW).unwrap();
      let archive = Pkcs12Archive::from_pkcs12(&generated.p12, TEST_PASS).unwrap();
      let mut truststore = KeyStore::new();
      truststore.add_entry("cert", KeyStoreEntry::Certificate(archive.certs[0].cert.clone()));
      let trust_p12 = truststore.writer(TEST_PASS).write().unwrap();
      let err = inspect_pkcs12(&trust_p12, TEST_PASS, None)
         .unwrap_err()
         .to_string();
      assert!(err.contains("no private key"), "got: {err}");
   }

   #[test]
   fn handles_multiple_aliases_and_requires_selection() {
      let first =
         generate_pkcs12(KeyAlgorithm::EcdsaP256, TEST_PASS, "alpha", "Alpha", TEST_NOW).unwrap();
      let second =
         generate_pkcs12(KeyAlgorithm::Rsa2048, TEST_PASS, "beta", "Beta", TEST_NOW).unwrap();
      let a = Pkcs12Archive::from_pkcs12(&first.p12, TEST_PASS).unwrap();
      let b = Pkcs12Archive::from_pkcs12(&second.p12, TEST_PASS).unwrap();
      let mut store = KeyStore::new();
      store.add_entry(
         "alpha",
         KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(
            b"id-alpha".to_vec(),
            a.keys[0].key.clone(),
            [a.certs[0].cert.clone()],
         )),
      );
      store.add_entry(
         "beta",
         KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(
            b"id-beta".to_vec(),
            b.keys[0].key.clone(),
            [b.certs[0].cert.clone()],
         )),
      );
      let multi = store.writer(TEST_PASS).write().unwrap();

      let inspection = inspect_pkcs12(&multi, TEST_PASS, Some(TEST_NOW)).unwrap();
      assert_eq!(inspection.aliases.len(), 2);
      assert_eq!(inspection.selected_alias, None);

      let err = load_pkcs12(&multi, TEST_PASS, None, Some(TEST_NOW))
         .err()
         .expect("multi-alias keystore must require explicit alias")
         .to_string();
      assert!(err.contains("multiple"), "got: {err}");

      let (_, chosen) = load_pkcs12(&multi, TEST_PASS, Some("beta"), Some(TEST_NOW)).unwrap();
      assert_eq!(chosen.sha256_fingerprint, second.info.sha256_fingerprint);
   }

   #[test]
   fn rejects_certificate_and_private_key_mismatch() {
      let first =
         generate_pkcs12(KeyAlgorithm::EcdsaP256, TEST_PASS, "a", "A", TEST_NOW).unwrap();
      let second =
         generate_pkcs12(KeyAlgorithm::EcdsaP256, TEST_PASS, "b", "B", TEST_NOW).unwrap();
      let a = Pkcs12Archive::from_pkcs12(&first.p12, TEST_PASS).unwrap();
      let b = Pkcs12Archive::from_pkcs12(&second.p12, TEST_PASS).unwrap();
      let mut store = KeyStore::new();
      store.add_entry(
         "mismatch",
         KeyStoreEntry::PrivateKeyChain(PrivateKeyChain::new(
            b"same-id".to_vec(),
            a.keys[0].key.clone(),
            [b.certs[0].cert.clone()],
         )),
      );
      let mismatched = store.writer(TEST_PASS).write().unwrap();

      let inspection = inspect_pkcs12(&mismatched, TEST_PASS, Some(TEST_NOW)).unwrap();
      assert!(!inspection.aliases[0].compatible);
      assert!(
         inspection.aliases[0]
            .issue
            .as_deref()
            .unwrap()
            .contains("does not match")
      );
      assert!(load_pkcs12(&mismatched, TEST_PASS, None, Some(TEST_NOW)).is_err());
   }

   #[test]
   fn rejects_short_password_on_generate() {
      let err = generate_pkcs12(KeyAlgorithm::EcdsaP256, "123", "sunbird", "Test", TEST_NOW)
         .unwrap_err()
         .to_string();
      assert!(err.contains("at least 6"));
   }

   #[test]
   fn stale_signature_detection_handles_case_and_sig_prefix() {
      assert!(crate::is_stale("stamp-cert-sha256"));
      assert!(crate::is_stale("META-INF/MANIFEST.MF"));
      assert!(crate::is_stale("META-INF/cert.rsa"));
      assert!(crate::is_stale("META-INF/CERT.SF"));
      assert!(crate::is_stale("META-INF/SIG-ANDROID"));
      assert!(!crate::is_stale("META-INF/services/foo"));
      assert!(!crate::is_stale("AndroidManifest.xml"));
   }

   #[test]
   fn p384_key_imports_and_signs() {
      let mut secret = Zeroizing::new([0u8; 48]);
      getrandom::fill(&mut *secret).unwrap();
      let key = p384::ecdsa::SigningKey::from_bytes((&*secret).into()).unwrap();
      let pkcs8 = Zeroizing::new(key.to_pkcs8_der().unwrap().as_bytes().to_vec());
      let generated = create_pkcs12_from_pkcs8(&pkcs8, TEST_PASS, "p384", "P384", TEST_NOW).unwrap();
      assert_eq!(generated.info.algorithm, "EC-P384");
      let (creds, _) = load_pkcs12(&generated.p12, TEST_PASS, None, Some(TEST_NOW)).unwrap();
      let apk = sample_apk(&creds);
      assert_eq!(apk, sample_apk_streamed(&creds));
   }
}
