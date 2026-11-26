//! Image payload checks shared by request input and tool results.

use base64::{Engine as _, engine::general_purpose::STANDARD};

/// Metadata issued by the runtime after storing and verifying one media object.
/// A reference alone grants no read permission; the store checks its recorded owner and content.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
pub struct MediaRef {
    pub id: String,
    pub mime_type: String,
    pub length: u64,
    pub sha256: String,
}

/// Encode verified image bytes for a temporary provider projection.
#[must_use]
pub fn encode_image_base64(bytes: &[u8]) -> String {
    STANDARD.encode(bytes)
}

pub(crate) mod binary_base64 {
    use super::*;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&base64::display::Base64Display::new(bytes, &STANDARD))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Wire {
            Encoded(String),
            Legacy(Vec<u8>),
        }
        match Wire::deserialize(deserializer)? {
            Wire::Encoded(encoded) => STANDARD.decode(encoded).map_err(serde::de::Error::custom),
            Wire::Legacy(bytes) => Ok(bytes),
        }
    }
}

/// Validate one supported image MIME type without decoding or copying its data.
pub fn validate_image_mime(mime: &str) -> crate::Result<()> {
    if matches!(
        mime,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    ) {
        Ok(())
    } else {
        Err(crate::ClawError::Serialization(format!(
            "unsupported image MIME type '{mime}'"
        )))
    }
}

/// Decode canonical Base64 only after checking the encoded and decoded byte bounds.
pub fn decode_image_base64(mime: &str, encoded: &str, max_bytes: usize) -> crate::Result<Vec<u8>> {
    validate_image_mime(mime)?;
    let encoded_limit = max_bytes
        .checked_add(2)
        .and_then(|bytes| (bytes / 3).checked_mul(4))
        .ok_or_else(|| crate::ClawError::ResourceLimit("image byte limit overflow".into()))?;
    if encoded.is_empty() || encoded.len() > encoded_limit {
        return Err(crate::ClawError::ResourceLimit(
            "image payload is empty or exceeds its byte limit".into(),
        ));
    }
    let bytes = STANDARD.decode(encoded).map_err(|error| {
        crate::ClawError::Serialization(format!("invalid canonical image Base64: {error}"))
    })?;
    if bytes.len() > max_bytes {
        return Err(crate::ClawError::ResourceLimit(
            "decoded image exceeds its byte limit".into(),
        ));
    }
    Ok(bytes)
}

/// Validate request-side encoding with a fixed buffer rather than allocating an image copy.
pub fn validate_image_base64(
    mime: &str,
    encoded: &str,
    max_encoded_bytes: usize,
) -> crate::Result<()> {
    use std::io::Read;
    validate_image_mime(mime)?;
    if encoded.is_empty() || encoded.len() > max_encoded_bytes {
        return Err(crate::ClawError::ResourceLimit(
            "encoded image exceeds its byte limit or is empty".into(),
        ));
    }
    let mut reader = base64::read::DecoderReader::new(encoded.as_bytes(), &STANDARD);
    let mut buffer = [0_u8; 4096];
    loop {
        let read = reader.read(&mut buffer).map_err(|error| {
            crate::ClawError::Serialization(format!("invalid canonical image Base64: {error}"))
        })?;
        if read == 0 {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn images_reject_bad_padding_trailing_bits_mime_and_both_byte_limits() {
        assert_eq!(decode_image_base64("image/png", "AQI=", 2).unwrap(), [1, 2]);
        for input in ["", "A", "AQI", "AQI==", "AR==", "A=AA", "AQI=\n"] {
            assert!(
                decode_image_base64("image/png", input, 16).is_err(),
                "{input}"
            );
            assert!(
                validate_image_base64("image/png", input, 16).is_err(),
                "{input}"
            );
        }
        assert!(decode_image_base64("text/html", "AQI=", 2).is_err());
        assert!(decode_image_base64("image/png", "AQI=", 1).is_err());
        assert!(decode_image_base64("image/png", "AQIDBA==", 2).is_err());
    }
}
