//! 五类文档的默认打开程序注册与状态回读。
//!
//! 原则：先注册候选并尽力用系统接口设置，随后读取系统实际生效的处理器。
//! 不篡改 Windows UserChoice 的受保护哈希；系统拒绝时由前端明确询问并引导到设置页。

use serde::Serialize;

const ASSOCIATIONS: [(&str, &str, &str); 5] = [
    ("md", "Markdown 文档", "net.daringfireball.markdown"),
    ("mm", "思维导图", "com.mdgo.mm"),
    ("opml", "大纲笔记", "com.mdgo.opml"),
    ("mmd", "Mermaid 图表", "com.mdgo.mmd"),
    ("excalidraw", "Excalidraw 白板", "com.mdgo.excalidraw"),
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AssociationStatus {
    pub ext: String,
    pub label: String,
    pub is_default: bool,
    pub current_handler: String,
    pub error: Option<String>,
}

#[cfg(target_os = "windows")]
fn current_exe_string() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

#[tauri::command]
pub fn external_associations_status() -> Vec<AssociationStatus> {
    ASSOCIATIONS
        .iter()
        .map(|(ext, label, uti)| {
            let (is_default, current_handler, error) = platform_status(ext, uti);
            AssociationStatus {
                ext: (*ext).to_string(),
                label: (*label).to_string(),
                is_default,
                current_handler,
                error,
            }
        })
        .collect()
}

#[tauri::command]
pub fn external_associations_apply_defaults() -> Vec<AssociationStatus> {
    ASSOCIATIONS
        .iter()
        .map(|(ext, label, uti)| {
            let mut error = platform_register_and_apply(ext, uti).err();
            let (is_default, current_handler, read_error) = platform_status(ext, uti);
            if error.is_none() {
                error = read_error;
            }
            AssociationStatus {
                ext: (*ext).to_string(),
                label: (*label).to_string(),
                is_default,
                current_handler,
                error,
            }
        })
        .collect()
}

#[tauri::command]
pub fn external_associations_open_settings() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        open::that("ms-settings:defaultapps").map_err(|e| format!("无法打开系统默认应用设置: {}", e))
    }
    #[cfg(target_os = "macos")]
    {
        // Ventura 及更新版本的系统设置“桌面与程序坞”扩展页；失败时前端给出访达操作说明。
        open::that("x-apple.systempreferences:com.apple.Desktop-Settings.extension")
            .map_err(|e| format!("无法打开系统设置: {}", e))
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    {
        Err("当前平台不支持".to_string())
    }
}

#[cfg(target_os = "windows")]
fn platform_status(ext: &str, _uti: &str) -> (bool, String, Option<String>) {
    use winreg::enums::{HKEY_CLASSES_ROOT, HKEY_CURRENT_USER};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let hkcr = RegKey::predef(HKEY_CLASSES_ROOT);
    let exe = current_exe_string().replace('\\', "/").to_ascii_lowercase();

    let user_choice = hkcu
        .open_subkey(format!(
            "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\.{}\\UserChoice",
            ext
        ))
        .ok()
        .and_then(|k| k.get_value::<String, _>("ProgId").ok());
    let prog_id = user_choice.or_else(|| {
        hkcu.open_subkey(format!("Software\\Classes\\.{}", ext))
            .ok()
            .and_then(|k| k.get_value::<String, _>("").ok())
            .filter(|s| !s.trim().is_empty())
    });
    let Some(prog_id) = prog_id else {
        return (false, "未设置默认程序".to_string(), None);
    };
    let command = hkcr
        .open_subkey(format!("{}\\shell\\open\\command", prog_id))
        .ok()
        .and_then(|k| k.get_value::<String, _>("").ok())
        .unwrap_or_default();
    let command_norm = command.replace('\\', "/").to_ascii_lowercase();
    let is_default = prog_id.to_ascii_lowercase().starts_with("mdgo.file.")
        || (!exe.is_empty() && command_norm.contains(&exe));
    let handler = if command.trim().is_empty() {
        if prog_id.to_ascii_lowercase().starts_with("mdgo.file.") {
            "mdgo".to_string()
        } else {
            prog_id
        }
    } else {
        command
    };
    (is_default, handler, None)
}

#[cfg(target_os = "windows")]
fn platform_register_and_apply(ext: &str, _uti: &str) -> Result<(), String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let exe = current_exe_string();
    if exe.is_empty() {
        return Err("无法确定当前程序路径".to_string());
    }
    let prog_id = format!("mdgo.File.{}", ext);
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (ext_key, _) = hkcu
        .create_subkey(format!("Software\\Classes\\.{}", ext))
        .map_err(|e| format!("写入 .{} 注册项失败: {}", ext, e))?;
    // 这是候选 ProgID 的首选值；Windows 10/11 若已有受保护的 UserChoice，系统仍优先它。
    ext_key
        .set_value("", &prog_id)
        .map_err(|e| format!("设置 .{} 候选失败: {}", ext, e))?;
    let (open_with, _) = hkcu
        .create_subkey(format!("Software\\Classes\\.{}\\OpenWithProgids", ext))
        .map_err(|e| format!("写入 .{} OpenWith 列表失败: {}", ext, e))?;
    let _ = open_with.set_value(&prog_id, &"");

    let (prog, _) = hkcu
        .create_subkey(format!("Software\\Classes\\{}", prog_id))
        .map_err(|e| format!("写入 {} 类型失败: {}", prog_id, e))?;
    let _ = prog.set_value("", &format!("mdgo {} 文件", ext));
    let (icon, _) = hkcu
        .create_subkey(format!("Software\\Classes\\{}\\DefaultIcon", prog_id))
        .map_err(|e| format!("写入图标失败: {}", e))?;
    let _ = icon.set_value("", &format!("\"{}\",0", exe));
    let (cmd, _) = hkcu
        .create_subkey(format!("Software\\Classes\\{}\\shell\\open\\command", prog_id))
        .map_err(|e| format!("写入打开命令失败: {}", e))?;
    cmd.set_value("", &format!("\"{}\" \"%1\"", exe))
        .map_err(|e| format!("设置打开命令失败: {}", e))?;

    let (caps, _) = hkcu
        .create_subkey("Software\\mdgo\\Capabilities\\FileAssociations")
        .map_err(|e| format!("写入关联能力失败: {}", e))?;
    let _ = caps.set_value(format!(".{}", ext), &prog_id);
    let (cap_root, _) = hkcu
        .create_subkey("Software\\mdgo\\Capabilities")
        .map_err(|e| format!("写入能力说明失败: {}", e))?;
    let _ = cap_root.set_value("ApplicationName", &"mdgo");
    let _ = cap_root.set_value("ApplicationDescription", &"mdgo 文档与图谱工具");
    let (registered, _) = hkcu
        .create_subkey("Software\\RegisteredApplications")
        .map_err(|e| format!("写入已注册应用失败: {}", e))?;
    let _ = registered.set_value("mdgo", &"Software\\mdgo\\Capabilities");
    Ok(())
}

#[cfg(target_os = "macos")]
mod mac {
    use std::ffi::{c_char, c_void};

    type CFStringRef = *const c_void;
    const UTF8: u32 = 0x0800_0100;
    const ROLES_ALL: u32 = 0xffff_ffff;

    #[link(name = "CoreServices", kind = "framework")]
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn LSSetDefaultRoleHandlerForContentType(
            content_type: CFStringRef,
            role: u32,
            handler_bundle_id: CFStringRef,
        ) -> i32;
        fn LSCopyDefaultRoleHandlerForContentType(content_type: CFStringRef, role: u32) -> CFStringRef;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFStringGetCString(the_string: CFStringRef, buffer: *mut c_char, size: isize, encoding: u32) -> u8;
        fn CFRelease(value: *const c_void);
    }

    fn cfstr(s: &str) -> Result<CFStringRef, String> {
        let c = std::ffi::CString::new(s).map_err(|_| "字符串包含 NUL".to_string())?;
        let cf = unsafe { CFStringCreateWithCString(std::ptr::null(), c.as_ptr(), UTF8) };
        if cf.is_null() { Err("创建系统类型标识失败".to_string()) } else { Ok(cf) }
    }

    fn cf_to_string(cf: CFStringRef) -> Option<String> {
        if cf.is_null() { return None; }
        let mut buf = [0u8; 1024];
        let ok = unsafe { CFStringGetCString(cf, buf.as_mut_ptr() as *mut c_char, buf.len() as isize, UTF8) };
        if ok == 0 { return None; }
        let len = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
        String::from_utf8(buf[..len].to_vec()).ok()
    }

    pub fn status(uti: &str) -> (bool, String, Option<String>) {
        let Ok(ct) = cfstr(uti) else { return (false, "未知".into(), Some("创建类型标识失败".into())); };
        let handler = unsafe { LSCopyDefaultRoleHandlerForContentType(ct, ROLES_ALL) };
        let result = cf_to_string(handler);
        if !handler.is_null() { unsafe { CFRelease(handler); } }
        unsafe { CFRelease(ct); }
        match result {
            Some(id) if id.eq_ignore_ascii_case("com.mdgo") => (true, "mdgo".to_string(), None),
            Some(id) => (false, id, None),
            None => (false, "未设置默认程序".to_string(), None),
        }
    }

    pub fn apply(uti: &str) -> Result<(), String> {
        let ct = cfstr(uti)?;
        let app = cfstr("com.mdgo")?;
        let rc = unsafe { LSSetDefaultRoleHandlerForContentType(ct, ROLES_ALL, app) };
        unsafe { CFRelease(ct); CFRelease(app); }
        if rc == 0 { Ok(()) } else { Err(format!("系统拒绝自动设置默认程序（错误 {}）", rc)) }
    }
}

#[cfg(target_os = "macos")]
fn platform_status(_ext: &str, uti: &str) -> (bool, String, Option<String>) {
    mac::status(uti)
}

#[cfg(target_os = "macos")]
fn platform_register_and_apply(_ext: &str, uti: &str) -> Result<(), String> {
    mac::apply(uti)
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_status(_ext: &str, _uti: &str) -> (bool, String, Option<String>) {
    (false, "不支持".to_string(), Some("当前平台不支持文件关联".to_string()))
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_register_and_apply(_ext: &str, _uti: &str) -> Result<(), String> {
    Err("当前平台不支持文件关联".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_always_reports_the_five_supported_extensions() {
        let list = external_associations_status();
        let exts: Vec<&str> = list.iter().map(|s| s.ext.as_str()).collect();
        assert_eq!(exts, vec!["md", "mm", "opml", "mmd", "excalidraw"]);
    }
}
