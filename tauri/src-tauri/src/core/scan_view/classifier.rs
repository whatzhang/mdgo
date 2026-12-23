#![allow(dead_code)]
// @generated from the previous frontend display classification map; backend is now the single source.
// The raw file metadata stays on FileNode; classification is computed from the extension.

pub const EXT_CATEGORY: &[(&str, &str)] = &[
    ("3ds", "媒体"),
    ("3gp", "媒体"),
    ("7z", "压缩文件"),
    ("aac", "媒体"),
    ("afdesign", "图表"),
    ("ai", "媒体"),
    ("asm", "后端"),
    ("astro", "前端"),
    ("avi", "媒体"),
    ("bak", "文档"),
    ("bash", "脚本"),
    ("bat", "脚本"),
    ("blend", "媒体"),
    ("bmp", "媒体"),
    ("bz2", "压缩文件"),
    ("c", "后端"),
    ("cache", "文档"),
    ("cfg", "文档"),
    ("cjs", "前端"),
    ("cmake", "后端"),
    ("cmd", "脚本"),
    ("conf", "文档"),
    ("cpp", "后端"),
    ("cs", "后端"),
    ("css", "前端"),
    ("csv", "文档"),
    ("cts", "前端"),
    ("dae", "媒体"),
    ("db", "数据库"),
    ("db3", "数据库"),
    ("dmg", "压缩文件"),
    ("doc", "文档"),
    ("dockerfile", "后端"),
    ("docm", "文档"),
    ("docx", "文档"),
    ("drawio", "图表"),
    ("env", "文档"),
    ("eot", "字体"),
    ("eps", "媒体"),
    ("epub", "文档"),
    ("excalidraw", "图表"),
    ("fbx", "媒体"),
    ("fig", "媒体"),
    ("flac", "媒体"),
    ("flv", "媒体"),
    ("gif", "媒体"),
    ("gitignore", "文档"),
    ("glyphs", "字体"),
    ("glyphs2", "字体"),
    ("go", "后端"),
    ("gradle", "后端"),
    ("groovy", "后端"),
    ("gz", "压缩文件"),
    ("h", "后端"),
    ("hpp", "后端"),
    ("htm", "前端"),
    ("html", "前端"),
    ("ico", "媒体"),
    ("idl", "后端"),
    ("ini", "文档"),
    ("java", "后端"),
    ("jpeg", "媒体"),
    ("jpg", "媒体"),
    ("js", "前端"),
    ("jsm", "前端"),
    ("json", "文档"),
    ("jsonc", "文档"),
    ("jsonl", "文档"),
    ("jsx", "前端"),
    ("kotlin", "后端"),
    ("kt", "前端"),
    ("ldf", "数据库"),
    ("less", "前端"),
    ("lock", "文档"),
    ("log", "文档"),
    ("m4a", "媒体"),
    ("m4v", "媒体"),
    ("makefile", "后端"),
    ("map", "文档"),
    ("markdown", "文档"),
    ("md", "文档"),
    ("mdf", "数据库"),
    ("mdown", "文档"),
    ("mdx", "文档"),
    ("mjs", "前端"),
    ("mkv", "媒体"),
    ("mmd", "图表"),
    ("mov", "媒体"),
    ("mp3", "媒体"),
    ("mp4", "媒体"),
    ("mpeg", "媒体"),
    ("mpg", "媒体"),
    ("mts", "前端"),
    ("mysql", "数据库"),
    ("obj", "媒体"),
    ("odp", "文档"),
    ("ods", "文档"),
    ("odt", "文档"),
    ("ogg", "媒体"),
    ("opus", "媒体"),
    ("otf", "字体"),
    ("pcss", "前端"),
    ("pdf", "文档"),
    ("pgsql", "数据库"),
    ("php", "后端"),
    ("plantuml", "图表"),
    ("png", "媒体"),
    ("postcss", "前端"),
    ("pot", "文档"),
    ("pps", "文档"),
    ("ppsm", "文档"),
    ("ppsx", "文档"),
    ("ppt", "文档"),
    ("pptm", "文档"),
    ("pptx", "文档"),
    ("properties", "文档"),
    ("proto", "后端"),
    ("ps1", "脚本"),
    ("psd", "媒体"),
    ("puml", "图表"),
    ("py", "后端"),
    ("pyw", "后端"),
    ("rar", "压缩文件"),
    ("raw", "媒体"),
    ("rb", "后端"),
    ("rlib", "后端"),
    ("rmeta", "后端"),
    ("rs", "后端"),
    ("rst", "文档"),
    ("rtf", "文档"),
    ("sass", "前端"),
    ("scala", "后端"),
    ("scss", "前端"),
    ("sh", "脚本"),
    ("sketch", "图表"),
    ("sql", "数据库"),
    ("sqlite", "数据库"),
    ("sqlite3", "数据库"),
    ("sqlitedb", "数据库"),
    ("stl", "媒体"),
    ("styl", "前端"),
    ("svelte", "前端"),
    ("svg", "媒体"),
    ("swift", "前端"),
    ("tar", "压缩文件"),
    ("tex", "文档"),
    ("text", "文档"),
    ("thrift", "后端"),
    ("tif", "媒体"),
    ("tiff", "媒体"),
    ("tmp", "文档"),
    ("toml", "文档"),
    ("ts", "前端"),
    ("tsm", "前端"),
    ("tsv", "文档"),
    ("tsx", "前端"),
    ("ttf", "字体"),
    ("txt", "文档"),
    ("vue", "前端"),
    ("wasm", "后端"),
    ("wav", "媒体"),
    ("webm", "媒体"),
    ("webp", "媒体"),
    ("wma", "媒体"),
    ("wmv", "媒体"),
    ("woff", "字体"),
    ("woff2", "字体"),
    ("xd", "图表"),
    ("xhtml", "前端"),
    ("xls", "文档"),
    ("xlsb", "文档"),
    ("xlsm", "文档"),
    ("xlsx", "文档"),
    ("xml", "文档"),
    ("xz", "压缩文件"),
    ("yaml", "文档"),
    ("yml", "文档"),
    ("zip", "压缩文件"),
    ("zsh", "脚本"),
];

pub const DOC_EXT: &[&str] = &["canvas", "cfg", "csv", "doc", "docm", "docx", "drawio", "epub", "excalidraw", "html", "markdown", "md", "mdown", "mdx", "mm", "mmd", "odp", "ods", "odt", "opml", "pdf", "plantuml", "pot", "pps", "ppsm", "ppsx", "ppt", "pptm", "pptx", "puml", "rtf", "tsv", "txt", "xls", "xlsb", "xlsm", "xlsx"];
pub const CODE_EXT: &[&str] = &["aptos", "asm", "asmx", "astro", "axaml", "bat", "c", "cjs", "cmd", "conf", "cpp", "cs", "css", "cts", "dockerfile", "env", "fs", "fsi", "fsscript", "fsx", "ghostty", "gitignore", "gnumakefile", "go", "gql", "gradle", "graphql", "groovy", "h", "hpp", "htm", "html", "idl", "iml", "ini", "java", "js", "jsm", "json", "jsonl", "jsx", "kt", "less", "log", "lua", "m", "makefile", "matlab", "mjs", "move", "mts", "pcss", "php", "pl", "pm", "pod", "postcss", "prisma", "properties", "proto", "ps1", "ps1xml", "psd1", "psm1", "py", "r", "R", "rb", "resx", "rs", "rst", "rust", "s", "sass", "scala", "scss", "sh", "sol", "sql", "styl", "sui", "svelte", "swift", "t", "thrift", "toml", "ts", "tsbuildinfo", "tsm", "tsx", "tt", "vb", "vbs", "vue", "vy", "xaml", "xhtml", "xml", "yaml", "yml"];
pub const VIDEO_EXT: &[&str] = &["3g2", "3gp", "asf", "avi", "divx", "f4v", "flv", "m3u8", "m4v", "mkv", "mov", "mp4", "mpd", "ogg", "ogv", "rm", "rmvb", "ts", "vob", "webm", "wmv"];
pub const IMAGE_EXT: &[&str] = &["ai", "arw", "bmp", "cr2", "dng", "gif", "heic", "heif", "ico", "jpeg", "jpg", "nef", "orf", "png", "psd", "raw", "svg", "tif", "tiff", "webp"];
pub const PIC_IMAGE_EXT: &[&str] = &["bmp", "gif", "ico", "jpeg", "jpg", "png", "svg", "webp"];
pub const RAW_EXT: &[&str] = &["3fr", "arw", "cr2", "dng", "erf", "nef", "orf", "pef", "raf", "raw", "rw2", "srf"];

pub fn category(ext: &str) -> &'static str {
    let ext = ext.to_lowercase();
    EXT_CATEGORY
        .binary_search_by(|(k, _)| k.cmp(&ext.as_str()))
        .ok()
        .map(|idx| EXT_CATEGORY[idx].1)
        .unwrap_or("其他")
}

pub fn icon_type(ext: &str) -> &'static str {
    let ext = ext.to_lowercase();
    if contains_ci(DOC_EXT, &ext) { return "doc"; }
    if contains_ci(CODE_EXT, &ext) { return "code"; }
    if contains_ci(IMAGE_EXT, &ext) { return "image"; }
    if contains_ci(VIDEO_EXT, &ext) { return "video"; }
    "other"
}

fn contains_ci(list: &[&str], needle: &str) -> bool {
    list.iter().any(|x| x.eq_ignore_ascii_case(needle))
}

pub fn is_picture(ext: &str) -> bool {
    contains_ci(PIC_IMAGE_EXT, &ext.to_lowercase())
}

pub fn is_document(ext: &str) -> bool {
    contains_ci(DOC_EXT, &ext.to_lowercase())
}

pub fn is_code(ext: &str) -> bool {
    contains_ci(CODE_EXT, &ext.to_lowercase())
}

pub fn is_image(ext: &str) -> bool {
    contains_ci(IMAGE_EXT, &ext.to_lowercase())
}

pub fn is_video(ext: &str) -> bool {
    contains_ci(VIDEO_EXT, &ext.to_lowercase())
}
