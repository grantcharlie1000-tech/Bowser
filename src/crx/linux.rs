//! The ring verification API takes the message and hashes it internally.
use super::*;
use ring::{digest, signature};

pub fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    digest::digest(&digest::SHA256, data)
        .as_ref()
        .try_into()
        .ok()
}

pub(super) fn signed_message(header: &[u8], archive: &[u8]) -> Result<Vec<u8>, CrxError> {
    let len = u32::try_from(header.len()).map_err(|_| CrxError::MalformedSignedData("too long"))?;
    Ok([SIGNATURE_CONTEXT, &len.to_le_bytes(), header, archive].concat())
}

impl PublicKey<'_> {
    pub(super) fn verify(&self, message: &[u8], signature: &[u8]) -> bool {
        match self {
            Self::Rsa { modulus, exponent } => signature::RsaPublicKeyComponents {
                n: *modulus,
                e: *exponent,
            }
            .verify(&signature::RSA_PKCS1_2048_8192_SHA256, message, signature)
            .is_ok(),
            Self::EcdsaP256 { xy } => {
                let mut point = [0u8; 65];
                point[0] = 4;
                point[1..].copy_from_slice(xy);
                ecdsa_der_to_p1363(signature).is_some_and(|sig| {
                    signature::UnparsedPublicKey::new(&signature::ECDSA_P256_SHA256_FIXED, point)
                        .verify(message, &sig)
                        .is_ok()
                })
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ring::{rand::SystemRandom, signature::KeyPair};

    fn varint(mut n: usize, out: &mut Vec<u8>) {
        while n >= 128 {
            out.push((n as u8 & 127) | 128);
            n >>= 7;
        }
        out.push(n as u8);
    }
    fn field(number: u32, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        varint((number as usize) << 3 | 2, &mut out);
        varint(data.len(), &mut out);
        out.extend_from_slice(data);
        out
    }

    pub(crate) fn signed_crx_for_tests(archive: &[u8]) -> (Vec<u8>, String, Vec<u8>) {
        let random = SystemRandom::new();
        let alg = &signature::ECDSA_P256_SHA256_ASN1_SIGNING;
        let pk = signature::EcdsaKeyPair::generate_pkcs8(alg, &random).unwrap();
        let pair = signature::EcdsaKeyPair::from_pkcs8(alg, pk.as_ref(), &random).unwrap();
        let mut spki = vec![0x30, 0x59, 0x30, 0x13, 6, 7];
        spki.extend(OID_EC_PUBLIC_KEY);
        spki.extend([6, 8]);
        spki.extend(OID_PRIME256V1);
        spki.extend([3, 66, 0]);
        spki.extend(pair.public_key().as_ref());
        let hash = sha256(&spki).unwrap();
        let id = id_from_digest(&hash);
        let signed = field(1, &hash[..16]);
        let proof = pair
            .sign(&random, &signed_message(&signed, archive).unwrap())
            .unwrap();
        let signer = [field(1, &spki), field(2, proof.as_ref())].concat();
        let header = [
            field(FIELD_SHA256_WITH_ECDSA, &signer),
            field(FIELD_SIGNED_HEADER_DATA, &signed),
        ]
        .concat();
        let mut crx = b"Cr24".to_vec();
        crx.extend(3u32.to_le_bytes());
        crx.extend((header.len() as u32).to_le_bytes());
        crx.extend(header);
        crx.extend(archive);
        (crx, id, spki)
    }

    #[test]
    fn requires_a_valid_proof_for_the_declared_identity_and_archive() {
        let (mut crx, id, key) = signed_crx_for_tests(b"PK\x03\x04test archive");
        let verified = verify_crx3_declared(&crx).unwrap();
        assert_eq!(verified.extension_id(), id);
        assert_eq!(verified.developer_public_key(), &key);
        assert!(
            verified
                .require_pinned_publisher(&[sha256(&key).unwrap()])
                .is_ok()
        );
        assert!(verified.require_pinned_publisher(&[[0; 32]]).is_err());
        assert!(verify_crx3(&crx, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa").is_err());
        *crx.last_mut().unwrap() ^= 1;
        assert!(matches!(
            verify_crx3(&crx, &id),
            Err(CrxError::SignatureInvalid)
        ));
    }
}
