use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub fn detect_ts_offset(buffer: &[u8]) -> isize {
    if buffer.len() <= 188 * 3 {
        return -1;
    }
    let limit = (buffer.len() - 188 * 3).min(20_000);
    for offset in 0..limit {
        if buffer[offset] == 0x47 {
            let mut is_ts = true;
            for j in 1..=3 {
                let next_sync = offset + j * 188;
                if next_sync >= buffer.len() || buffer[next_sync] != 0x47 {
                    is_ts = false;
                    break;
                }
            }
            if is_ts {
                return offset as isize;
            }
        }
    }
    -1
}

pub fn detect_xor_key(buffer: &[u8]) -> i16 {
    for key in 0u8..=255 {
        let sync_byte = 0x47 ^ key;
        let mut is_match = true;
        for i in 0..4 {
            let pos = i * 188;
            if pos >= buffer.len() || buffer[pos] != sync_byte {
                is_match = false;
                break;
            }
        }
        if is_match {
            return key as i16;
        }
    }
    -1
}

pub fn apply_decryption(
    buffer: &[u8],
    method: &str,
    key: &str,
    iv: &str,
    strip_bytes: usize,
    media_sequence: u64,
    segment_index: usize,
) -> Result<Vec<u8>, String> {
    match method {
        "none" | "" => Ok(buffer.to_vec()),
        "strip" => {
            if strip_bytes >= buffer.len() {
                Ok(Vec::new())
            } else {
                Ok(buffer[strip_bytes..].to_vec())
            }
        }
        "xor" => {
            let key_str = if key.is_empty() { "0" } else { key };
            let key_bytes: Vec<u8> = if let Some(hex_str) = key_str.strip_prefix("0x").or_else(|| key_str.strip_prefix("0X")) {
                if hex_str.len() % 2 == 1 {
                    hex::decode(format!("0{}", hex_str)).unwrap_or_else(|_| vec![0])
                } else {
                    hex::decode(hex_str).unwrap_or_else(|_| vec![0])
                }
            } else if key_str.chars().all(|c| c.is_ascii_digit()) {
                vec![key_str.parse::<u8>().unwrap_or(0)]
            } else {
                key_str.as_bytes().to_vec()
            };

            if key_bytes.is_empty() {
                return Ok(buffer.to_vec());
            }
            let out = buffer
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ key_bytes[i % key_bytes.len()])
                .collect();
            Ok(out)
        }
        "aes-128" => {
            let clean_key = key.trim().trim_start_matches("0x").trim_start_matches("0X");
            let key_bytes = hex::decode(clean_key).map_err(|e| format!("Geçersiz AES-128 key hex: {}", e))?;
            if key_bytes.len() != 16 {
                return Err(format!("AES-128 anahtarı 16 byte olmalı (gelen: {})", key_bytes.len()));
            }

            let clean_iv = iv.trim().trim_start_matches("0x").trim_start_matches("0X");
            let mut iv_arr = [0u8; 16];
            if !clean_iv.is_empty() {
                if !clean_iv.is_ascii() {
                    return Err("Geçersiz AES-128 IV (ASCII dışı karakter)".to_string());
                }
                let padded = if clean_iv.len() < 32 {
                    format!("{:0>32}", clean_iv)
                } else {
                    clean_iv[clean_iv.len() - 32..].to_string()
                };
                let iv_vec = hex::decode(&padded).map_err(|e| format!("Geçersiz AES-128 IV hex: {}", e))?;
                iv_arr.copy_from_slice(&iv_vec[..16]);
            } else {
                let seq = media_sequence.wrapping_add(segment_index as u64);
                iv_arr[8..16].copy_from_slice(&seq.to_be_bytes());
            }

            let mut buf = buffer.to_vec();
            let dec = Aes128CbcDec::new_from_slices(&key_bytes, &iv_arr)
                .map_err(|e| format!("AES-128 init hatası: {}", e))?;
            let decrypted = dec
                .decrypt_padded_mut::<Pkcs7>(&mut buf)
                .map_err(|_| "AES-128 PKCS7 çözme hatası".to_string())?;
            Ok(decrypted.to_vec())
        }
        _ => Ok(buffer.to_vec()),
    }
}
