//! [INPUT]: 依赖 aes、md-5、base64、rand、reqwest 与 crate::ilink 的协议结构与客户端。
//! [OUTPUT]: 提供纯安全 Rust 的 AES-128-ECB+PKCS#7、密钥解析、图片 MIME 识别、入站媒体下载解密落盘与出站加密上传。
//! [POS]: 媒体层；ilink 不依赖它，bridge 通过它把微信图片/文件送入 Jcode 并把本地图片/文件发回微信。
//! [PROTOCOL]: Update this header on change, then check CLAUDE.md

use crate::ilink::{
    BaseInfo, CDN_BASE_URL, CDN_TIMEOUT_SECS, GetUploadUrlRequest, IlinkClient, ImageItem,
    MEDIA_TYPE_FILE, MEDIA_TYPE_IMAGE, MediaInfo, build_file_message, build_image_message,
    url_encode,
};
use aes::Aes128;
use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use md5::{Digest, Md5};
use rand::{Rng, RngCore};
use reqwest::blocking::Client;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

/// 单条入站/出站媒体默认上限，与 `jcode-sdk` 内联图片/视频上限一致（16 MiB）。
pub const MAX_MEDIA_BYTES: usize = 16 * 1024 * 1024;
/// 媒体绝对上限（64 MiB）。
pub const HARD_CAP_MEDIA_BYTES: usize = 64 * 1024 * 1024;
/// 出站文件大小上限（64 MiB）；bridge 的路径沙箱在读取前以 `metadata` 预检此值，`upload_outbound` 复用同一上限。
pub const MAX_OUTBOUND_FILE_BYTES: u64 = HARD_CAP_MEDIA_BYTES as u64;
/// 入站文件统一落盘到工作目录下的隐藏子目录。
pub const INBOUND_DIR_NAME: &str = ".jcode-weixin-inbound";

const MAX_DOWNLOAD_ATTEMPTS: usize = 3;
const IMAGE_EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif"];

/// PKCS#7 填充后的密文长度：即使明文正好是 16 的倍数也会追加一整块填充。
pub fn aes_ecb_padded_size(raw_len: usize) -> usize {
    ((raw_len / 16) + 1) * 16
}

pub fn encrypt_aes_128_ecb(plaintext: &[u8], key: &[u8; 16]) -> Vec<u8> {
    let cipher = Aes128::new_from_slice(key).expect("AES-128 密钥固定为 16 字节");
    let pad = 16 - (plaintext.len() % 16);
    let mut buffer = Vec::with_capacity(plaintext.len() + pad);
    buffer.extend_from_slice(plaintext);
    buffer.extend(std::iter::repeat_n(pad as u8, pad));
    for chunk in buffer.chunks_exact_mut(16) {
        let block = aes::Block::from_mut_slice(chunk);
        cipher.encrypt_block(block);
    }
    buffer
}

pub fn decrypt_aes_128_ecb(ciphertext: &[u8], key: &[u8; 16]) -> Result<Vec<u8>> {
    if ciphertext.is_empty() || ciphertext.len() % 16 != 0 {
        bail!("AES-128-ECB 密文长度无效: {} 字节", ciphertext.len());
    }
    let cipher = Aes128::new_from_slice(key).map_err(|_| anyhow!("AES-128 密钥长度无效"))?;
    let mut plaintext = ciphertext.to_vec();
    for chunk in plaintext.chunks_exact_mut(16) {
        let block = aes::Block::from_mut_slice(chunk);
        cipher.decrypt_block(block);
    }
    let pad = *plaintext
        .last()
        .ok_or_else(|| anyhow!("AES 解密结果为空"))? as usize;
    if pad == 0 || pad > 16 || pad > plaintext.len() {
        bail!("AES PKCS#7 填充无效");
    }
    if !plaintext[plaintext.len() - pad..]
        .iter()
        .all(|&byte| byte as usize == pad)
    {
        bail!("AES PKCS#7 填充字节不一致");
    }
    plaintext.truncate(plaintext.len() - pad);
    Ok(plaintext)
}

fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub fn decode_hex_key_16(hex: &str) -> Result<[u8; 16]> {
    let bytes = hex.as_bytes();
    if bytes.len() != 32 {
        bail!("AES 十六进制密钥长度必须为 32 位，实际为 {}", bytes.len());
    }
    let mut key = [0u8; 16];
    for index in 0..16 {
        let high = hex_nibble(bytes[index * 2])
            .ok_or_else(|| anyhow!("AES 十六进制密钥包含非法字符"))?;
        let low = hex_nibble(bytes[index * 2 + 1])
            .ok_or_else(|| anyhow!("AES 十六进制密钥包含非法字符"))?;
        key[index] = (high << 4) | low;
    }
    Ok(key)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

/// 解析线上 `aes_key`：Base64 解码后 16 字节直接作密钥；32 字节 ASCII 十六进制文本转 16 字节密钥。
pub fn parse_aes_key(aes_key_b64: &str) -> Result<[u8; 16]> {
    let trimmed = aes_key_b64.trim();
    if trimmed.is_empty() {
        bail!("AES 密钥为空");
    }
    let decoded = STANDARD
        .decode(trimmed)
        .map_err(|error| anyhow!("AES 密钥不是有效的 Base64: {error}"))?;
    match decoded.len() {
        16 => {
            let mut key = [0u8; 16];
            key.copy_from_slice(&decoded);
            Ok(key)
        }
        32 => {
            let text = std::str::from_utf8(&decoded)
                .map_err(|_| anyhow!("AES 密钥不是有效的十六进制文本"))?;
            decode_hex_key_16(text)
        }
        other => bail!("AES 密钥解码后长度无效: {other}（应为 16 或 32 字节）"),
    }
}

/// 依据魔数识别入站图片 MIME；无法识别时回退 `image/jpeg`。
pub fn detect_image_mime(data: &[u8]) -> &'static str {
    if data.starts_with(&[0xff, 0xd8, 0xff]) {
        "image/jpeg"
    } else if data.starts_with(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]) {
        "image/png"
    } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
        "image/gif"
    } else if data.len() >= 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        "image/webp"
    } else {
        "image/jpeg"
    }
}

/// 判断本地文件名是否为可内联发送的图片扩展名（大小写不敏感）。
pub fn is_image_file_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| IMAGE_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// 去除路径分隔符并替换 Windows 非法字符，防止入站文件名逃逸落盘目录。
pub fn sanitize_file_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut cleaned = String::with_capacity(base.len());
    for ch in base.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }
    let trimmed = cleaned.trim().trim_end_matches('.').trim();
    let candidate = if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        "file".to_string()
    } else {
        trimmed.to_string()
    };
    let limited: String = candidate.chars().take(120).collect();
    if limited.is_empty() {
        "file".to_string()
    } else {
        limited
    }
}

/// 入站图片解密：`image_item.aeskey`（32 位十六进制）优先，其次 `media.aes_key`（Base64），都没有则按明文返回。
pub fn decrypt_image_bytes(raw: &[u8], image: &ImageItem) -> Result<Vec<u8>> {
    let hex_key = image.aeskey.trim();
    if !hex_key.is_empty() {
        let key = decode_hex_key_16(hex_key)?;
        return decrypt_aes_128_ecb(raw, &key);
    }
    let b64_key = image.media.aes_key.trim();
    if !b64_key.is_empty() && image.media.encrypt_type != Some(0) {
        let key = parse_aes_key(b64_key)?;
        return decrypt_aes_128_ecb(raw, &key);
    }
    Ok(raw.to_vec())
}

enum DownloadFailure {
    Fatal(anyhow::Error),
    Transient(anyhow::Error),
}

fn download_once(
    http: &Client,
    url: &str,
    cap: usize,
) -> std::result::Result<Vec<u8>, DownloadFailure> {
    // 密文最多比明文多一个 PKCS#7 块（16 字节）。
    let limit = cap.saturating_add(16);
    let response = http
        .get(url)
        .timeout(Duration::from_secs(CDN_TIMEOUT_SECS))
        .send()
        .map_err(|error| DownloadFailure::Transient(anyhow!("媒体下载请求失败: {error}")))?;
    let status = response.status();
    if !status.is_success() {
        let message = format!("媒体下载失败: HTTP {status}");
        if status.is_client_error() {
            return Err(DownloadFailure::Fatal(anyhow!(message)));
        }
        return Err(DownloadFailure::Transient(anyhow!(message)));
    }
    if let Some(length) = response.content_length() {
        if length > limit as u64 {
            return Err(DownloadFailure::Fatal(anyhow!(
                "媒体文件超过大小上限（{cap} 字节）"
            )));
        }
    }
    let mut reader = response.take(limit as u64 + 1);
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .map_err(|error| DownloadFailure::Transient(anyhow!("读取媒体响应失败: {error}")))?;
    if bytes.len() > limit {
        return Err(DownloadFailure::Fatal(anyhow!(
            "媒体文件超过大小上限（{cap} 字节）"
        )));
    }
    Ok(bytes)
}

/// 下载 CDN 媒体原始字节；4xx 与超限不重试，瞬时错误最多尝试 3 次。
pub fn download_bytes(http: &Client, media: &MediaInfo, cap: usize) -> Result<Vec<u8>> {
    let cap = cap.min(HARD_CAP_MEDIA_BYTES);
    let url = if !media.full_url.trim().is_empty() {
        media.full_url.trim().to_string()
    } else if !media.encrypt_query_param.trim().is_empty() {
        format!(
            "{CDN_BASE_URL}/download?encrypted_query_param={}",
            url_encode(media.encrypt_query_param.trim())
        )
    } else {
        bail!("媒体缺少下载地址");
    };
    let mut last_error = None;
    for attempt in 1..=MAX_DOWNLOAD_ATTEMPTS {
        match download_once(http, &url, cap) {
            Ok(bytes) => return Ok(bytes),
            Err(DownloadFailure::Fatal(error)) => return Err(error),
            Err(DownloadFailure::Transient(error)) => {
                last_error = Some(error);
                if attempt < MAX_DOWNLOAD_ATTEMPTS {
                    thread::sleep(Duration::from_millis(500 * attempt as u64));
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("媒体下载失败")))
}

/// 下载入站文件/视频并按 `media.aes_key` 解密；无密钥时按明文返回。
pub fn fetch_inbound_blob(ilink: &IlinkClient, media: &MediaInfo) -> Result<Vec<u8>> {
    let raw = download_bytes(ilink.http(), media, MAX_MEDIA_BYTES)?;
    let key_text = media.aes_key.trim();
    if key_text.is_empty() || media.encrypt_type == Some(0) {
        return Ok(raw);
    }
    let key = parse_aes_key(key_text)?;
    decrypt_aes_128_ecb(&raw, &key)
}

/// 下载并解密入站图片，返回可直接交给 `jcode_sdk::RunOptions::images` 的 `(MIME, Base64)`。
pub fn prepare_inbound_image(ilink: &IlinkClient, image: &ImageItem) -> Result<(String, String)> {
    let raw = download_bytes(ilink.http(), &image.media, MAX_MEDIA_BYTES)?;
    let plain = decrypt_image_bytes(&raw, image)?;
    if plain.len() > MAX_MEDIA_BYTES {
        bail!("图片超过大小上限（{MAX_MEDIA_BYTES} 字节）");
    }
    let mime = detect_image_mime(&plain);
    Ok((mime.to_string(), STANDARD.encode(&plain)))
}

/// 把入站文件写入 `<working_dir>/.jcode-weixin-inbound/<8位随机十六进制>-<安全文件名>`。
pub fn save_inbound_file(
    working_dir: &Path,
    original_name: &str,
    bytes: &[u8],
) -> Result<PathBuf> {
    let inbound_dir = working_dir.join(INBOUND_DIR_NAME);
    fs::create_dir_all(&inbound_dir)
        .with_context(|| format!("无法创建入站目录 {}", inbound_dir.display()))?;
    let safe_name = sanitize_file_name(original_name);
    let prefix: u32 = rand::rng().random();
    let path = inbound_dir.join(format!("{prefix:08x}-{safe_name}"));
    fs::write(&path, bytes).with_context(|| format!("保存入站文件 {} 失败", path.display()))?;
    Ok(path)
}

fn upload_outbound(
    ilink: &IlinkClient,
    to_user_id: &str,
    context_token: &str,
    bytes: &[u8],
    media_type: u32,
    file_name: &str,
) -> Result<()> {
    if bytes.len() as u64 > MAX_OUTBOUND_FILE_BYTES {
        bail!("文件超过大小上限（{MAX_OUTBOUND_FILE_BYTES} 字节）");
    }
    let raw_size = bytes.len();
    let digest = Md5::digest(bytes);
    let raw_md5 = hex_encode(digest.as_slice());
    let padded_size = aes_ecb_padded_size(raw_size);

    let mut filekey_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut filekey_bytes);
    let filekey = hex_encode(&filekey_bytes);
    let mut aes_bytes = [0u8; 16];
    rand::rng().fill_bytes(&mut aes_bytes);
    let aeskey_hex = hex_encode(&aes_bytes);

    let request = GetUploadUrlRequest {
        filekey: filekey.clone(),
        media_type,
        to_user_id: to_user_id.to_string(),
        rawsize: raw_size,
        rawfilemd5: raw_md5,
        filesize: padded_size,
        no_need_thumb: true,
        aeskey: aeskey_hex.clone(),
        base_info: BaseInfo::current(),
    };
    let upload = ilink.get_upload_url(&request)?;
    let upload_url = if let Some(full) = upload
        .upload_full_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        full.to_string()
    } else if let Some(param) = upload
        .upload_param
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        format!(
            "{CDN_BASE_URL}/upload?encrypted_query_param={}&filekey={}",
            url_encode(param),
            url_encode(&filekey)
        )
    } else {
        bail!("getuploadurl 未返回上传地址");
    };

    let ciphertext = encrypt_aes_128_ecb(bytes, &aes_bytes);
    let ciphertext_len = ciphertext.len();
    let response = ilink
        .http()
        .post(&upload_url)
        .timeout(Duration::from_secs(CDN_TIMEOUT_SECS))
        .header("Content-Type", "application/octet-stream")
        .body(ciphertext)
        .send()
        .map_err(|error| anyhow!("CDN 上传请求失败: {error}"))?;
    let status = response.status();
    let download_param = response
        .headers()
        .get("x-encrypted-param")
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    if !status.is_success() {
        bail!("CDN 上传失败: HTTP {status}");
    }
    let download_param =
        download_param.ok_or_else(|| anyhow!("CDN 上传响应缺少 x-encrypted-param"))?;

    let message = if media_type == MEDIA_TYPE_IMAGE {
        build_image_message(
            to_user_id,
            context_token,
            &download_param,
            &aeskey_hex,
            ciphertext_len,
        )
    } else {
        build_file_message(
            to_user_id,
            context_token,
            &download_param,
            &aeskey_hex,
            file_name,
            raw_size,
        )
    };
    ilink.send_message(&message)
}

pub fn upload_image(
    ilink: &IlinkClient,
    to_user_id: &str,
    context_token: &str,
    bytes: &[u8],
) -> Result<()> {
    upload_outbound(ilink, to_user_id, context_token, bytes, MEDIA_TYPE_IMAGE, "")
}

pub fn upload_file(
    ilink: &IlinkClient,
    to_user_id: &str,
    context_token: &str,
    file_name: &str,
    bytes: &[u8],
) -> Result<()> {
    upload_outbound(
        ilink,
        to_user_id,
        context_token,
        bytes,
        MEDIA_TYPE_FILE,
        file_name,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: [u8; 16] = [
        0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee,
        0xff,
    ];

    #[test]
    fn aes_round_trip_for_boundary_lengths() {
        for len in [0usize, 1, 15, 16, 17, 33, 64, 255] {
            let plaintext: Vec<u8> = (0..len).map(|index| (index * 7 % 251) as u8).collect();
            let ciphertext = encrypt_aes_128_ecb(&plaintext, &KEY);
            assert_eq!(ciphertext.len(), aes_ecb_padded_size(len));
            assert_eq!(ciphertext.len() % 16, 0);
            let decrypted = decrypt_aes_128_ecb(&ciphertext, &KEY).unwrap();
            assert_eq!(decrypted, plaintext);
        }
    }

    #[test]
    fn aes_round_trip_empty_15_16_33_exact_sizes() {
        assert_eq!(encrypt_aes_128_ecb(&[], &KEY).len(), 16);
        assert_eq!(encrypt_aes_128_ecb(&[1u8; 15], &KEY).len(), 16);
        assert_eq!(encrypt_aes_128_ecb(&[1u8; 16], &KEY).len(), 32);
        assert_eq!(encrypt_aes_128_ecb(&[1u8; 33], &KEY).len(), 48);
        for len in [0usize, 15, 16, 33] {
            let plaintext = vec![0xabu8; len];
            let ciphertext = encrypt_aes_128_ecb(&plaintext, &KEY);
            assert_eq!(decrypt_aes_128_ecb(&ciphertext, &KEY).unwrap(), plaintext);
        }
    }

    #[test]
    fn aes_ecb_padded_size_table() {
        assert_eq!(aes_ecb_padded_size(0), 16);
        assert_eq!(aes_ecb_padded_size(1), 16);
        assert_eq!(aes_ecb_padded_size(15), 16);
        assert_eq!(aes_ecb_padded_size(16), 32);
        assert_eq!(aes_ecb_padded_size(17), 32);
        assert_eq!(aes_ecb_padded_size(33), 48);
    }

    #[test]
    fn decrypt_rejects_empty_unaligned_and_bad_padding() {
        assert!(decrypt_aes_128_ecb(&[], &KEY).is_err());
        assert!(decrypt_aes_128_ecb(&[0u8; 15], &KEY).is_err());

        // 用零密钥直接加密全零块：解密后末字节为 0，PKCS#7 填充非法。
        let zero_key = [0u8; 16];
        let cipher = Aes128::new_from_slice(&zero_key).unwrap();
        let mut block = aes::Block::clone_from_slice(&[0u8; 16]);
        cipher.encrypt_block(&mut block);
        assert!(decrypt_aes_128_ecb(&block, &zero_key).is_err());
    }

    #[test]
    fn parse_aes_key_accepts_raw_16_bytes_and_hex_text() {
        let raw_b64 = STANDARD.encode(KEY);
        assert_eq!(parse_aes_key(&raw_b64).unwrap(), KEY);

        let hex_text = "00112233445566778899aabbccddeeff";
        let hex_b64 = STANDARD.encode(hex_text.as_bytes());
        assert_eq!(parse_aes_key(&hex_b64).unwrap(), KEY);
    }

    #[test]
    fn parse_aes_key_rejects_invalid_inputs() {
        assert!(parse_aes_key("").is_err());
        assert!(parse_aes_key("not base64!!").is_err());
        assert!(parse_aes_key(&STANDARD.encode([0u8; 8])).is_err());
        assert!(parse_aes_key(&STANDARD.encode([b'z'; 32])).is_err());
        assert!(parse_aes_key(&STANDARD.encode(b"00112233445566778899aabbccddeef")).is_err());
    }

    #[test]
    fn detect_image_mime_by_magic_bytes() {
        assert_eq!(detect_image_mime(&[0xff, 0xd8, 0xff, 0xe0]), "image/jpeg");
        assert_eq!(
            detect_image_mime(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0x00]),
            "image/png"
        );
        assert_eq!(detect_image_mime(b"GIF87a..."), "image/gif");
        assert_eq!(detect_image_mime(b"GIF89a..."), "image/gif");
        assert_eq!(detect_image_mime(b"RIFF\0\0\0\0WEBPdata"), "image/webp");
        assert_eq!(detect_image_mime(b"unknown"), "image/jpeg");
    }

    #[test]
    fn image_file_name_extension_check() {
        assert!(is_image_file_name("photo.JPG"));
        assert!(is_image_file_name("a.jpeg"));
        assert!(is_image_file_name("a.png"));
        assert!(is_image_file_name("a.webp"));
        assert!(is_image_file_name("a.gif"));
        assert!(!is_image_file_name("report.pdf"));
        assert!(!is_image_file_name("noext"));
    }

    #[test]
    fn sanitize_file_name_strips_paths_and_forbidden_chars() {
        assert_eq!(
            sanitize_file_name("..\\..\\evil/a:b<c>d|e?f*g\".txt"),
            "a_b_c_d_e_f_g_.txt"
        );
        assert_eq!(sanitize_file_name("../.."), "file");
        assert_eq!(sanitize_file_name("   "), "file");
        assert_eq!(sanitize_file_name("report.pdf."), "report.pdf");
        assert_eq!(sanitize_file_name("C:\\Users\\me\\报告.docx"), "报告.docx");
    }

    #[test]
    fn decrypt_image_uses_hex_aeskey_first_then_media_key() {
        let plaintext: &[u8] = b"fake png bytes for the round trip";
        let ciphertext = encrypt_aes_128_ecb(plaintext, &KEY);
        let hex_key = "00112233445566778899aabbccddeeff";

        let with_hex = ImageItem {
            aeskey: hex_key.to_string(),
            media: MediaInfo {
                aes_key: STANDARD.encode([9u8; 16]),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(decrypt_image_bytes(&ciphertext, &with_hex).unwrap(), plaintext);

        let with_b64 = ImageItem {
            media: MediaInfo {
                aes_key: STANDARD.encode(hex_key.as_bytes()),
                encrypt_type: Some(1),
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(decrypt_image_bytes(&ciphertext, &with_b64).unwrap(), plaintext);

        let plain = ImageItem::default();
        assert_eq!(decrypt_image_bytes(plaintext, &plain).unwrap(), plaintext);
    }

    #[test]
    fn save_inbound_file_writes_prefixed_file_in_isolated_dir() {
        let temp = tempfile::tempdir().unwrap();
        let path = save_inbound_file(temp.path(), "..\\..\\危险:文件?.txt", b"hello").unwrap();
        assert_eq!(
            path.parent().unwrap(),
            temp.path().join(INBOUND_DIR_NAME).as_path()
        );
        let file_name = path.file_name().unwrap().to_str().unwrap().to_string();
        assert_eq!(file_name.len(), 8 + 1 + "危险_文件_.txt".len());
        assert_eq!(&file_name[8..9], "-");
        assert!(file_name.ends_with("-危险_文件_.txt"));
        assert_eq!(fs::read(&path).unwrap(), b"hello".as_slice());
    }
}
