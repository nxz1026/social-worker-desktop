use serde_json::Value;
use std::fs;
use std::io::{self, Cursor};
use std::path::Path;
use zip::ZipArchive;

/// 解析 FastAPI/服务端错误消息，兼容字符串 `detail` 与对象 `detail.message`（如 409 冲突）。
pub fn extract_error_message(status: u16, val: &Value) -> String {
    if let Some(detail) = val.get("detail") {
        if let Some(s) = detail.as_str() {
            let t = s.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        } else if let Some(msg) = detail.get("message").and_then(|v| v.as_str()) {
            let t = msg.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
    }
    if let Some(msg) = val.get("message").and_then(|v| v.as_str()) {
        let t = msg.trim();
        if !t.is_empty() {
            return t.to_string();
        }
    }
    format!("HTTP {status}")
}

/// 判断是否为远端 SHA256 版本冲突（HTTP 409）。
pub fn is_sha256_conflict(status: u16, val: &Value) -> bool {
    if status != 409 {
        return false;
    }
    if let Some(code) = val
        .get("detail")
        .and_then(|d| d.get("code"))
        .and_then(|c| c.as_str())
    {
        return code == "SHA256_CONFLICT";
    }
    true
}

/// 安全解压服务端生成的活动归档 ZIP 到指定目录（使用 `enclosed_name()` 防止 Zip-Slip 路径穿越）。
pub fn extract_zip_safely(zip_bytes: &[u8], dest_dir: &Path) -> Result<usize, String> {
    let reader = Cursor::new(zip_bytes);
    let mut archive = ZipArchive::new(reader).map_err(|e| format!("无法解析压缩包: {e}"))?;
    let mut extracted = 0usize;

    for i in 0..archive.len() {
        let mut file = archive
            .by_index(i)
            .map_err(|e| format!("读取压缩包条目失败: {e}"))?;
        let Some(rel_path) = file.enclosed_name().map(|p| p.to_path_buf()) else {
            return Err(format!("压缩包包含不安全路径，已中止解压: {}", file.name()));
        };
        let out_path = dest_dir.join(&rel_path);
        if file.is_dir() {
            fs::create_dir_all(&out_path).map_err(|e| format!("创建目录失败: {e}"))?;
            continue;
        }
        if let Some(parent) = out_path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建父目录失败: {e}"))?;
        }
        let mut outfile =
            fs::File::create(&out_path).map_err(|e| format!("创建本地文件失败: {e}"))?;
        io::copy(&mut file, &mut outfile).map_err(|e| format!("写入本地文件失败: {e}"))?;
        extracted += 1;
    }
    Ok(extracted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;
    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    fn make_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = Vec::new();
        {
            let mut zw = ZipWriter::new(Cursor::new(&mut buf));
            let opts = SimpleFileOptions::default();
            for (name, data) in entries {
                zw.start_file(*name, opts).unwrap();
                zw.write_all(data).unwrap();
            }
            zw.finish().unwrap();
        }
        buf
    }

    #[test]
    fn test_extract_error_message_and_conflict() {
        let v_str = json!({ "detail": "无权访问" });
        assert_eq!(extract_error_message(403, &v_str), "无权访问");
        assert!(!is_sha256_conflict(403, &v_str));

        let v_obj = json!({
            "detail": {
                "code": "SHA256_CONFLICT",
                "message": "远端文件已被更新"
            }
        });
        assert_eq!(extract_error_message(409, &v_obj), "远端文件已被更新");
        assert!(is_sha256_conflict(409, &v_obj));

        let v_other_409 = json!({
            "detail": {
                "code": "OTHER_CONFLICT",
                "message": "其他冲突"
            }
        });
        assert!(!is_sha256_conflict(409, &v_other_409));

        let v_empty = json!({});
        assert_eq!(extract_error_message(500, &v_empty), "HTTP 500");
        assert!(is_sha256_conflict(409, &v_empty));
    }

    #[test]
    fn test_extract_zip_safely_valid() {
        let tmp = std::env::temp_dir().join(format!("sw_zip_ok_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let data = make_zip(&[
            ("01-方案/plan.txt", b"hello plan"),
            ("02-简报/brief.txt", b"hello brief"),
        ]);
        let count = extract_zip_safely(&data, &tmp).unwrap();
        assert_eq!(count, 2);
        assert_eq!(fs::read(tmp.join("01-方案/plan.txt")).unwrap(), b"hello plan");
        assert_eq!(fs::read(tmp.join("02-简报/brief.txt")).unwrap(), b"hello brief");
        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn test_extract_zip_safely_rejects_zip_slip() {
        let tmp = std::env::temp_dir().join(format!("sw_zip_slip_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        let data = make_zip(&[("../evil.txt", b"boom")]);
        let err = extract_zip_safely(&data, &tmp).unwrap_err();
        assert!(err.contains("不安全路径"));
        let _ = fs::remove_dir_all(&tmp);
    }
}
