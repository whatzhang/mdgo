//! 资源附件扫描器：并行读取 + 解析，线性聚合为前端快照。
//!
//! 并发模型：
//! - 附件哈希与文档读取/引用解析通过 `rayon::join` 同时进行；
//! - 每一边内部按文件并行（外部 I/O / CPU 解析互不阻塞）；
//! - 聚合按文档大小顺序遍历 `HashMap` 索引，整体 O(文件数 + 文档字节 + 引用条数)，
//!   避免对每个引用做全量查找或重复累加文件大小。
//!
//! 约定：凡无法确认的范围都显式计数（failed / unsupported），不进入“可安全清理”结论。

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use chrono::{Local, TimeZone};
use rayon::prelude::*;

use super::manifest::{load_manifest_checked, refresh_conflicts};
use super::model::*;
use super::parser::{MarkdownHtmlReferenceParser, OutlineReferenceParser, ParsedReference, ReferenceParser};
use super::repository::{
    extension_of, AssetRepository, DocumentEntry, LocalAssetRepository, ScanConfig,
};

pub struct AssetScanner<R: AssetRepository, P: ReferenceParser> {
    repo: R,
    parser: P,
    cancel: Option<Arc<AtomicBool>>,
}

impl<R: AssetRepository, P: ReferenceParser> AssetScanner<R, P> {
    pub fn new(repo: R, parser: P) -> Self {
        Self { repo, parser, cancel: None }
    }

    /// 为每个文档根据扩展名选择合适的解析器；.opml/.mm 走大纲解析器。
    fn parse_doc(&self, entry: &DocumentEntry, content: &str) -> Vec<ParsedReference> {
        if matches!(
            entry.kind,
            super::repository::DocumentKind::OutlineOpml | super::repository::DocumentKind::MindMapMm
        ) {
            OutlineReferenceParser::new().parse(content, &entry.rel_path)
        } else {
            self.parser.parse(content, &entry.rel_path)
        }
    }

    /// 可选取消令牌：显式扫描请求可中途取消；普通扫描不传。
    pub fn with_cancel(mut self, cancel: Arc<AtomicBool>) -> Self {
        self.cancel = Some(cancel);
        self
    }

    fn is_cancelled(&self) -> bool {
        self.cancel
            .as_ref()
            .map(|flag| flag.load(Ordering::Relaxed))
            .unwrap_or(false)
    }

    pub fn scan(&self) -> Result<AssetSnapshot, String> {
        if self.is_cancelled() {
            return Err("扫描已取消".into());
        }
        let started = Instant::now();
        let (mut manifest, manifest_warning) = load_manifest_checked(self.repo.root());
        refresh_conflicts(self.repo.root(), &mut manifest);

        if !self.repo.assets_exist() {
            let now = Local::now();
            return Ok(AssetSnapshot {
                scan: ScanSummary {
                    id: format!("ASSET-{}", now.format("%Y%m%d-%H%M%S")),
                    at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
                    duration_ms: started.elapsed().as_millis() as u64,
                    files: 0,
                    docs: 0,
                    parsed: 0,
                    failed: 0,
                    unsupported: 0,
                    invalid_refs: 0,
                    assets_missing: true,
                    cleanup_blocked: false,
                    cleanup_block_reason: None,
                },
                aggregate: AggregateStats::default(),
                files: Vec::new(),
                broken_refs: Vec::new(),
                path_moved_refs: Vec::new(),
                documents: Vec::new(),
                doc_types: Vec::new(),
                duplicate_groups: Vec::new(),
                duplicate_summary: DuplicateSummary::default(),
                bin: manifest.bin,
                records: manifest.records,
                restores: manifest.restores,
                manifest_warning: manifest_warning.clone(),
            });
        }

        let asset_entries = self.repo.collect_assets()?;
        let all_docs = self.repo.collect_documents()?;
        let (parsable_docs, unsupported_docs): (Vec<_>, Vec<_>) = all_docs
            .into_iter()
            .partition(|d| d.kind.is_parsable());
        let unsupported_count = unsupported_docs.len() as u32;
        let docs_total = (parsable_docs.len() + unsupported_docs.len()) as u32;

        // 两个重分支并行：A. 流式哈希全部附件；B. 读取并解析所有可解析文档。
        let (hashes, doc_results) = rayon::join(
            || {
                asset_entries
                    .par_iter()
                    .map(|entry| {
                        if self.is_cancelled() {
                            return None;
                        }
                        self.repo.hash_file(&entry.abs_path).ok()
                    })
                    .collect::<Vec<_>>()
            },
            || {
                parsable_docs
                    .par_iter()
                    .map(|entry| {
                        if self.is_cancelled() {
                            return Err("扫描已取消".to_string());
                        }
                        self.repo
                            .read_text(&entry.abs_path)
                            .map(|text| self.parse_doc(entry, &text))
                    })
                    .collect::<Vec<Result<Vec<ParsedReference>, String>>>()
            },
        );
        // 已在任务进行中取消：不返回可能不完整的统计快照。
        if self.is_cancelled() {
            return Err("扫描已取消".into());
        }

        let mut files: Vec<AssetFile> = asset_entries
            .iter()
            .zip(hashes.into_iter())
            .map(|(entry, hash_pair)| {
                let size_bytes = hash_pair.as_ref().map(|(_, size)| *size).unwrap_or(entry.size);
                let ext = extension_of(&entry.name);
                AssetFile {
                    id: format!("asset:{}", entry.rel_path),
                    name: entry.name.clone(),
                    ext,
                    path: entry.rel_path.clone(),
                    size_mb: bytes_to_mb(size_bytes),
                    size_bytes,
                    modified: format_epoch(entry.modified),
                    created: format_epoch(entry.created),
                    hash: hash_pair.map(|(hash, _)| hash),
                    ref_docs: 0,
                    ref_count: 0,
                    refs: Vec::new(),
                }
            })
            .collect();

        let mut asset_index: HashMap<String, usize> = HashMap::with_capacity(files.len());
        let mut asset_lower: HashMap<String, usize> = HashMap::with_capacity(files.len());
        for (index, file) in files.iter().enumerate() {
            asset_index.insert(file.path.clone(), index);
            asset_lower.entry(file.path.to_lowercase()).or_insert(index);
        }

        // 先把成功的解析结果归到稳定的文档索引。
        let mut docs: Vec<DocumentInfo> = Vec::with_capacity(parsable_docs.len());
        let mut parsed_inputs: Vec<(&DocumentEntry, Vec<ParsedReference>, usize)> = Vec::new();
        let mut failed_count: u32 = 0;
        let mut path_moved_refs: Vec<PathMovedReference> = Vec::new();

        for (entry, result) in parsable_docs.iter().zip(doc_results.into_iter()) {
            match result {
                Ok(refs) => {
                    let index = docs.len();
                    docs.push(DocumentInfo {
                        index,
                        name: entry.name.clone(),
                        path: entry.rel_path.clone(),
                        doc_type: entry.kind.type_name().to_string(),
                        refs: 0,
                        assets: 0,
                        size_mb: 0.0,
                    });
                    parsed_inputs.push((entry, refs, index));
                }
                Err(_) => {
                    failed_count += 1;
                }
            }
        }

        // 文档 → 附件引用聚合；每个 (doc,target) 在这里合并，减少后续写入与统计次数。
        let mut doc_assets: Vec<HashSet<usize>> = vec![HashSet::new(); docs.len()];
        let mut broken_refs: Vec<BrokenReference> = Vec::new();

        struct RefGroup {
            target: String,
            count: u32,
            line: u32,
            ref_type: String,
            raw: String,
            path_moved: bool,
        }

        for (entry, refs, doc_index) in parsed_inputs {
            // 关键：普通引用与「路径漂移」引用必须分开聚合。
            // 二者可能解析到同一个 target（例如文档同时写了正确路径 ../mdgo_assets/x.png
            // 和错误路径 ../../mdgo_assets/x.png / mdgo_assets/x.png）。若只按 target 合并，
            // 整组只取第一条引用的 path_moved 标志：正确引用排在前面时，错误写法会被当成
            // 正常引用一起吞掉（既不计入失效引用，也不计入路径变更）。
            let mut per_target: HashMap<String, RefGroup> = HashMap::new();
            let mut per_moved: HashMap<(String, String), RefGroup> = HashMap::new();
            for reference in refs {
                if reference.path_moved {
                    let key = (reference.target.clone(), reference.raw.clone());
                    let group = per_moved.entry(key).or_insert_with(|| RefGroup {
                        target: reference.target.clone(),
                        count: 0,
                        line: reference.line,
                        ref_type: reference.ref_type.clone(),
                        raw: reference.raw.clone(),
                        path_moved: true,
                    });
                    group.count = group.count.saturating_add(1);
                } else {
                    let group = per_target.entry(reference.target.clone()).or_insert_with(|| RefGroup {
                        target: reference.target.clone(),
                        count: 0,
                        line: reference.line,
                        ref_type: reference.ref_type.clone(),
                        raw: reference.raw.clone(),
                        path_moved: false,
                    });
                    group.count = group.count.saturating_add(1);
                }
            }
            // 普通引用按 target 聚合；路径漂移引用按 (target, 原始写法) 各留一条，便于 UI 逐条展示。
            let mut groups: Vec<RefGroup> =
                per_target.into_values().chain(per_moved.into_values()).collect();
            groups.sort_by(|a, b| {
                (a.line, &a.raw, a.path_moved).cmp(&(b.line, &b.raw, b.path_moved))
            });

            let doc_name = docs[doc_index].name.clone();
            let doc_path = docs[doc_index].path.clone();
            let doc_type = docs[doc_index].doc_type.clone();
            let mut added_refs: u32 = 0;
            for group in groups {
                let target = group.target.clone();
                added_refs = added_refs.saturating_add(group.count);
                let asset_rel = target
                    .strip_prefix("mdgo_assets/")
                    .unwrap_or(target.as_str());
                if let Some(&asset_idx) = asset_index.get(asset_rel) {
                    // 路径漂移但文件实际存在：不写入正常 refs，而是写入 path_moved_refs。
                    if group.path_moved {
                        let actual = format!("mdgo_assets/{}", files[asset_idx].path);
                        let expected_rel = relative_between_docs(&doc_path, &actual);
                        path_moved_refs.push(PathMovedReference {
                            id: format!("pm:{}:{}:{}", entry.rel_path, group.line, target),
                            doc_index,
                            doc: doc_name.clone(),
                            doc_path: doc_path.clone(),
                            doc_type: doc_type.clone(),
                            original: group.raw.clone(),
                            expected: target.clone(),
                            expected_rel,
                            actual,
                            line: group.line,
                        });
                        continue;
                    }
                    let mut_refs = &mut files[asset_idx].refs;
                    mut_refs.push(AssetReference {
                        doc_index,
                        doc: doc_name.clone(),
                        doc_path: doc_path.clone(),
                        doc_type: doc_type.clone(),
                        count: group.count,
                        ref_type: group.ref_type,
                        line: group.line,
                    });
                    doc_assets[doc_index].insert(asset_idx);
                    continue;
                }

                let basename_of_target = asset_rel
                    .rsplit_once('/')
                    .map(|(_, b)| b)
                    .unwrap_or(asset_rel);
                // 在文档当前位置下不存在的目标：按 basename 在 mdgo_assets 全库中找同名文件。
                // 若存在，则说明文档位置已变更、原相对路径漂移，但附件仍在。
                let moved_idx = files
                    .iter()
                    .enumerate()
                    .find(|(_, f)| f.path.rsplit_once('/').map(|(_, b)| b).unwrap_or(&f.path) == basename_of_target)
                    .map(|(i, _)| i);
                // 先判大小写不敏感的精确路径匹配：这是“路径大小写不一致”，不是“文档移动”。
                let case_match_idx = asset_lower
                    .get(&asset_rel.to_lowercase())
                    .copied()
                    .filter(|&i| files[i].path.to_lowercase() == asset_rel.to_lowercase());
                if let Some(actual_idx) = case_match_idx {
                    broken_refs.push(BrokenReference {
                        id: format!("br:{}:{}:{}", entry.rel_path, group.line, target),
                        doc_index,
                        original: group.raw,
                        target: format!("mdgo_assets/{}", files[actual_idx].path),
                        ref_type: group.ref_type,
                        line: group.line,
                        loc: None,
                        reason: "路径大小写不一致".to_string(),
                        tone: "amber".to_string(),
                    });
                    continue;
                }
                // 再判 basename 命中：文件实际还在，只是文档当前位置与相对路径不符。
                if let Some(actual_idx) = moved_idx {
                    // 文件实际还在，只是文档当前位置与相对路径不符。
                    let actual = format!("mdgo_assets/{}", files[actual_idx].path);
                    let expected_rel = relative_between_docs(&doc_path, &actual);
                    path_moved_refs.push(PathMovedReference {
                        id: format!("pm:{}:{}:{}", entry.rel_path, group.line, target),
                        doc_index,
                        doc: doc_name.clone(),
                        doc_path: doc_path.clone(),
                        doc_type: doc_type.clone(),
                        original: group.raw.clone(),
                        expected: target.clone(),
                        expected_rel,
                        actual: actual.clone(),
                        line: group.line,
                    });
                    continue;
                }
                broken_refs.push(BrokenReference {
                    id: format!("br:{}:{}:{}", entry.rel_path, group.line, target),
                    doc_index,
                    original: group.raw,
                    target,
                    ref_type: group.ref_type,
                    line: group.line,
                    loc: None,
                    reason: "文件不存在".to_string(),
                    tone: "red".to_string(),
                });
            }
            docs[doc_index].refs = docs[doc_index].refs.saturating_add(added_refs);
        }

        for (doc_index, doc) in docs.iter_mut().enumerate() {
            let set = &doc_assets[doc_index];
            doc.assets = set.len() as u32;
            let bytes: u64 = set.iter().map(|&i| files[i].size_bytes).sum();
            doc.size_mb = round_mb(bytes);
        }
        for file in &mut files {
            file.refs.sort_by_key(|r| (r.doc_index, r.line));
            file.ref_docs = file.refs.len() as u32;
            file.ref_count = file.refs.iter().map(|r| r.count).sum();
        }
        broken_refs.sort_by(|a, b| {
            (a.doc_index, a.line, &a.original).cmp(&(b.doc_index, b.line, &b.original))
        });

        let aggregate = aggregate_files(&files);
        let doc_types = aggregate_doc_types(&docs, &files, &doc_assets);
        let (duplicate_groups, duplicate_summary) = aggregate_duplicates(&files);

        let now = Local::now();
        let cleanup_block_reason = auto_cleanup_block_reason(failed_count, unsupported_count);
        let scan = ScanSummary {
            id: format!("ASSET-{}", now.format("%Y%m%d-%H%M%S")),
            at: now.format("%Y-%m-%d %H:%M:%S").to_string(),
            duration_ms: started.elapsed().as_millis() as u64,
            files: files.len() as u32,
            docs: docs_total,
            parsed: docs.len() as u32,
            failed: failed_count,
            unsupported: unsupported_count,
            invalid_refs: broken_refs.len() as u32,
            assets_missing: false,
            cleanup_blocked: cleanup_block_reason.is_some(),
            cleanup_block_reason,
        };

        log::debug!(
            "[assets] scan root={} files={} docs={} parsed={} failed={} unsupported={} invalidRefs={} durationMs={}",
            self.repo.root().display(),
            scan.files,
            scan.docs,
            scan.parsed,
            scan.failed,
            scan.unsupported,
            scan.invalid_refs,
            scan.duration_ms
        );

        Ok(AssetSnapshot {
            scan,
            aggregate,
            files,
            broken_refs,
            path_moved_refs,
            documents: docs,
            doc_types,
            duplicate_groups,
            duplicate_summary,
            bin: manifest.bin,
            records: manifest.records,
            restores: manifest.restores,
            manifest_warning,
        })
    }
}

/// 命令/清理层共用的扫描入口；每次扫描创建独立仓储与解析器，线程安全。
pub fn scan_root(root: &Path, config: &ScanConfig) -> Result<AssetSnapshot, String> {
    scan_root_with_cancel(root, config, None)
}

/// 允许调用方传入取消令牌；取消时返回 Err("扫描已取消")，不会产生半成品快照。
pub fn scan_root_with_cancel(
    root: &Path,
    config: &ScanConfig,
    cancel: Option<Arc<AtomicBool>>,
) -> Result<AssetSnapshot, String> {
    let repo = LocalAssetRepository::new(root, config.clone())?;
    let parser = MarkdownHtmlReferenceParser::new();
    let mut scanner = AssetScanner::new(repo, parser);
    if let Some(cancel) = cancel {
        scanner = scanner.with_cancel(cancel);
    }
    scanner.scan()
}

/// 计算 `doc_rel_path`（文档相对根路径）到 `asset_root_rel`（附件相对根路径）的相对路径。
/// 用于"路径变更"场景：给用户展示"按文档当前位置，附件该怎么写"。
fn relative_between_docs(doc_rel_path: &str, asset_root_rel: &str) -> String {
    let doc_parts: Vec<&str> = doc_rel_path.split('/').filter(|p| !p.is_empty()).collect();
    let asset_parts: Vec<&str> = asset_root_rel.split('/').filter(|p| !p.is_empty()).collect();
    // 去掉文档文件名，得到文档所在目录。
    let doc_dir = &doc_parts[..doc_parts.len().saturating_sub(1)];
    let mut common = 0;
    while common < doc_dir.len() && common < asset_parts.len() && doc_dir[common] == asset_parts[common] {
        common += 1;
    }
    let up = doc_dir.len() - common;
    let mut out = Vec::new();
    for _ in 0..up {
        out.push("..");
    }
    out.extend_from_slice(&asset_parts[common..]);
    let s = out.join("/");
    if s.is_empty() {
        "./".to_string()
    } else if !s.starts_with("../") && !s.starts_with("./") {
        format!("./{}", s)
    } else {
        s
    }
}

fn aggregate_files(files: &[AssetFile]) -> AggregateStats {
    struct ExtAcc {
        count: u32,
        ref_count: u32,
        size_bytes: u64,
        ref_bytes: u64,
        max_bytes: u64,
    }

    let mut total_bytes: u64 = 0;
    let mut ref_bytes: u64 = 0;
    let mut ref_files: u32 = 0;
    let mut exts: HashMap<String, ExtAcc> = HashMap::new();

    for file in files {
        total_bytes += file.size_bytes;
        let acc = exts.entry(file.ext.clone()).or_insert(ExtAcc {
            count: 0,
            ref_count: 0,
            size_bytes: 0,
            ref_bytes: 0,
            max_bytes: 0,
        });
        acc.count = acc.count.saturating_add(1);
        acc.size_bytes += file.size_bytes;
        acc.max_bytes = acc.max_bytes.max(file.size_bytes);
        if file.ref_docs > 0 {
            ref_files = ref_files.saturating_add(1);
            ref_bytes += file.size_bytes;
            acc.ref_count = acc.ref_count.saturating_add(1);
            acc.ref_bytes += file.size_bytes;
        }
    }

    let total_files = files.len() as u32;
    let total_mb = round_mb(total_bytes);
    let ref_mb = round_mb(ref_bytes);
    let unref_mb = round_mb(total_bytes.saturating_sub(ref_bytes));
    let unref_files = total_files.saturating_sub(ref_files);
    let mut ext_stats: Vec<ExtensionStat> = exts
        .into_iter()
        .map(|(ext, acc)| {
            let size_mb = round_mb(acc.size_bytes);
            let ext_ref_mb = round_mb(acc.ref_bytes);
            let count = acc.count;
            let ref_count = acc.ref_count;
            ExtensionStat {
                key: ext.clone(),
                label: if ext == "none" { "无扩展名".to_string() } else { ext.clone() },
                ext,
                count,
                ref_count,
                size_mb,
                ref_mb: ext_ref_mb,
                unref_count: count.saturating_sub(ref_count),
                unref_mb: round_mb(acc.size_bytes.saturating_sub(acc.ref_bytes)),
                avg: if count > 0 { round_mb(acc.size_bytes / u64::from(count)) } else { 0.0 },
                max_mb: round_mb(acc.max_bytes),
                rate: if count > 0 { ref_count as f64 / count as f64 * 100.0 } else { 0.0 },
                count_share: if total_files > 0 { count as f64 / total_files as f64 * 100.0 } else { 0.0 },
                size_share: if total_bytes > 0 { acc.size_bytes as f64 / total_bytes as f64 * 100.0 } else { 0.0 },
            }
        })
        .collect();
    ext_stats.sort_by(|a, b| {
        b.count
            .cmp(&a.count)
            .then_with(|| b.size_bytes_order().cmp(&a.size_bytes_order()))
            .then_with(|| a.ext.cmp(&b.ext))
    });

    AggregateStats {
        total_files,
        total_mb,
        ref_files,
        ref_mb,
        unref_files,
        unref_mb,
        rate: if total_files > 0 { ref_files as f64 / total_files as f64 * 100.0 } else { 0.0 },
        exts: ext_stats,
    }
}

/// 仅用于排序时根据 `size_mb` 近似比较；避免另建字段。
trait ExtSortKey {
    fn size_bytes_order(&self) -> u64;
}
impl ExtSortKey for ExtensionStat {
    fn size_bytes_order(&self) -> u64 {
        (self.size_mb * 1_048_576.0).round() as u64
    }
}

fn aggregate_doc_types(
    docs: &[DocumentInfo],
    files: &[AssetFile],
    doc_assets: &[HashSet<usize>],
) -> Vec<DocTypeStat> {
    struct TypeAcc {
        docs: u32,
        refs: u32,
        assets: HashSet<usize>,
    }
    let mut map: HashMap<String, TypeAcc> = HashMap::new();
    for (i, doc) in docs.iter().enumerate() {
        let acc = map.entry(doc.doc_type.clone()).or_insert(TypeAcc {
            docs: 0,
            refs: 0,
            assets: HashSet::new(),
        });
        acc.docs = acc.docs.saturating_add(1);
        acc.refs = acc.refs.saturating_add(doc.refs);
        acc.assets.extend(doc_assets[i].iter().copied());
    }
    let mut out: Vec<DocTypeStat> = map
        .into_iter()
        .map(|(doc_type, acc)| {
            let mut bytes: u64 = 0;
            let mut images: u32 = 0;
            let mut unique_files: HashSet<&str> = HashSet::new();
            for &i in &acc.assets {
                bytes += files[i].size_bytes;
                unique_files.insert(files[i].path.as_str());
                if is_image_ext(&files[i].ext) {
                    images += 1;
                }
            }
            let assets = unique_files.len() as u32;
            DocTypeStat {
                doc_type,
                docs: acc.docs,
                assets,
                refs: acc.refs,
                size_mb: round_mb(bytes),
                images,
                others: assets.saturating_sub(images),
            }
        })
        .collect();
    out.sort_by(|a, b| b.refs.cmp(&a.refs).then_with(|| a.doc_type.cmp(&b.doc_type)));
    out
}

fn aggregate_duplicates(files: &[AssetFile]) -> (Vec<DuplicateGroup>, DuplicateSummary) {
    let mut by_hash: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, file) in files.iter().enumerate() {
        if let Some(hash) = file.hash.as_deref() {
            by_hash.entry(hash).or_default().push(index);
        }
    }
    let mut groups: Vec<DuplicateGroup> = Vec::new();
    let mut redundant: u32 = 0;
    let mut release_bytes: u64 = 0;
    let mut occupied_bytes: u64 = 0;

    for (hash, mut indexes) in by_hash {
        if indexes.len() < 2 {
            continue;
        }
        indexes.sort_by(|&a, &b| files[a].path.cmp(&files[b].path));
        let first = &files[indexes[0]];
        let copies: Vec<DuplicateCopy> = indexes
            .iter()
            .enumerate()
            .map(|(copy_index, &i)| {
                let f = &files[i];
                let doc_indexes: Vec<usize> = f.refs.iter().map(|r| r.doc_index).collect();
                DuplicateCopy {
                    index: copy_index,
                    name: f.name.clone(),
                    path: f.path.clone(),
                    ref_docs: f.ref_docs,
                    ref_count: f.ref_count,
                    doc_indexes,
                }
            })
            .collect();
        let extra = (copies.len() - 1) as u64;
        redundant = redundant.saturating_add(extra as u32);
        release_bytes += first.size_bytes.saturating_mul(extra);
        occupied_bytes += first.size_bytes.saturating_mul(copies.len() as u64);
        groups.push(DuplicateGroup {
            // 用完整 SHA-256 做 id（原先只取前 16 位 hex，存在理论碰撞导致两组共享 id 的隐患）。
            id: format!("dup:{}", hash),
            name: first.name.clone(),
            ext: first.ext.clone(),
            size_mb: first.size_mb,
            hash: hash.to_string(),
            copies,
        });
    }
    groups.sort_by(|a, b| {
        b.size_mb
            .partial_cmp(&a.size_mb)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.copies.len().cmp(&a.copies.len()))
            .then_with(|| a.name.cmp(&b.name))
    });
    let group_count = groups.len() as u32;
    (
        groups,
        DuplicateSummary {
            groups: group_count,
            redundant,
            release_mb: round_mb(release_bytes),
            occupied_mb: round_mb(occupied_bytes),
        },
    )
}

pub fn bytes_to_mb(bytes: u64) -> f64 {
    (bytes as f64 / 1_048_576.0 * 10_000.0).round() / 10_000.0
}

fn round_mb(bytes: u64) -> f64 {
    bytes_to_mb(bytes)
}

fn format_epoch(secs: u64) -> String {
    if secs == 0 {
        return String::new();
    }
    Local
        .timestamp_opt(secs as i64, 0)
        .single()
        .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}

fn is_image_ext(ext: &str) -> bool {
    matches!(
        ext,
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" | "bmp" | "tif" | "tiff" | "ico" | "avif"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::assets::repository::LocalAssetRepository;
    use std::fs;

    fn write(root: &Path, rel: &str, bytes: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, bytes).unwrap();
    }

    #[test]
    fn scan_aggregates_references_broken_refs_and_duplicates_in_one_pass() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "mdgo_assets/diagrams/arch.png", b"same-png");
        write(root, "mdgo_assets/archive/arch-copy.png", b"same-png");
        write(root, "mdgo_assets/unused.zip", b"unused");
        write(root, "mdgo_assets/report.pdf", b"pdfdata");
        write(
            root,
            "docs/guide.md",
            "![arch](../mdgo_assets/diagrams/arch.png)\n[again](../mdgo_assets/diagrams/arch.png)\n[ghost](../mdgo_assets/missing.png)\n[ext](https://example.com/mdgo_assets/x.png)\n".as_bytes(),
        );
        write(
            root,
            "site/page.html",
            "<img src=\"../mdgo_assets/diagrams/arch.png\"><img src=\"../mdgo_assets/missing.png\">".as_bytes(),
        );
        write(root, "docs/todo.pdf", b"not a real pdf");
        let config = ScanConfig::default();
        let repo = LocalAssetRepository::new(root, config.clone()).unwrap();
        let scanner = AssetScanner::new(repo, MarkdownHtmlReferenceParser::new());
        let snapshot = scanner.scan().unwrap();

        assert_eq!(snapshot.scan.files, 4);
        assert_eq!(snapshot.scan.docs, 3);
        assert_eq!(snapshot.scan.parsed, 2);
        assert_eq!(snapshot.scan.failed, 0);
        assert_eq!(snapshot.scan.unsupported, 1);
        assert_eq!(snapshot.aggregate.total_files, 4);
        assert_eq!(snapshot.aggregate.ref_files, 1);
        assert_eq!(snapshot.aggregate.unref_files, 3);
        assert_eq!(snapshot.broken_refs.len(), 2);

        let arch = snapshot.files.iter().find(|f| f.path == "diagrams/arch.png").unwrap();
        assert_eq!(arch.ref_docs, 2);
        assert_eq!(arch.ref_count, 3);
        assert_eq!(arch.refs.iter().map(|r| r.count).sum::<u32>(), 3);

        let stats = snapshot.aggregate.exts.iter().find(|e| e.ext == "png").unwrap();
        assert_eq!(stats.count, 2);
        assert_eq!(stats.unref_count, 1);

        assert_eq!(snapshot.duplicate_groups.len(), 1);
        assert_eq!(snapshot.duplicate_groups[0].copies.len(), 2);
        assert_eq!(snapshot.duplicate_summary.redundant, 1);

        let docs = snapshot.doc_types.iter().find(|d| d.doc_type == "Markdown").unwrap();
        assert_eq!(docs.docs, 1);
        assert_eq!(docs.assets, 1);
        assert_eq!(docs.refs, 3);
    }

    #[test]
    fn missing_assets_returns_empty_snapshot_with_clear_flag() {
        let tmp = tempfile::tempdir().unwrap();
        fs::write(tmp.path().join("note.md"), "hello").unwrap();
        let snapshot = scan_root(tmp.path(), &ScanConfig::default()).unwrap();
        assert!(snapshot.scan.assets_missing);
        assert_eq!(snapshot.scan.files, 0);
        assert!(snapshot.files.is_empty());
    }

    #[test]
    fn case_mismatch_is_reported_as_case_problem_not_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "mdgo_assets/images/photo.png", b"png");
        write(root, "docs/guide.md", b"![photo](../mdgo_assets/Images/photo.png)\n");
        let snapshot = scan_root(root, &ScanConfig::default()).unwrap();
        assert_eq!(snapshot.broken_refs.len(), 1);
        assert_eq!(snapshot.broken_refs[0].reason, "路径大小写不一致");
        assert_eq!(snapshot.broken_refs[0].tone, "amber");
        assert_eq!(snapshot.broken_refs[0].target, "mdgo_assets/images/photo.png");
        assert_eq!(snapshot.files[0].ref_docs, 0);
    }

    #[test]
    fn moved_doc_detected_when_file_still_exists_under_different_relative_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "mdgo_assets/images/photo.png", b"png");
        write(root, "md/a/b/c/guide.md", b"![photo](../../../mdgo_assets/images/photo.png)\n");
        let snapshot = scan_root(root, &ScanConfig::default()).unwrap();
        // ../../../mdgo_assets/... 按字面量兜底命中 mdgo_assets/images/photo.png；
        // 但这是“文档被移动后路径漂移”的引用，应归入 path_moved_refs。
        assert_eq!(snapshot.path_moved_refs.len(), 1);
        assert_eq!(snapshot.files[0].ref_docs, 0);
        assert_eq!(snapshot.documents[0].assets, 0);
        let m = &snapshot.path_moved_refs[0];
        assert_eq!(m.expected, "mdgo_assets/images/photo.png");
        assert_eq!(m.actual, "mdgo_assets/images/photo.png");
        assert_eq!(m.doc_path, "md/a/b/c/guide.md");
    }

    #[test]
    fn cancelled_scan_returns_error_instead_of_partial_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "mdgo_assets/a.png", b"png");
        write(root, "docs/guide.md", b"![a](../mdgo_assets/a.png)\n");
        let repo = LocalAssetRepository::new(root, ScanConfig::default()).unwrap();
        let flag = Arc::new(AtomicBool::new(true));
        let scanner = AssetScanner::new(repo, MarkdownHtmlReferenceParser::new()).with_cancel(flag);
        let error = scanner.scan().unwrap_err();
        assert!(error.contains("取消"), "{error}");
    }

    #[test]
    fn mixed_valid_and_invalid_refs_to_same_asset_are_not_swallowed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write(root, "mdgo_assets/md/pic.png", b"png");
        write(
            root,
            "日记/2026-12-21.md",
            b"![ok](../mdgo_assets/md/pic.png)\n![bad1](../../mdgo_assets/md/pic.png)\n![bad2](mdgo_assets/md/pic.png)\n",
        );
        let snapshot = scan_root(root, &ScanConfig::default()).unwrap();
        // 正确引用仍然计入正常引用
        let asset = snapshot.files.iter().find(|f| f.path == "md/pic.png").unwrap();
        assert_eq!(asset.ref_docs, 1);
        assert_eq!(asset.ref_count, 1);
        // 两条错误写法都要被扫出来（不能因为与正确引用 target 相同而被吞掉）
        assert_eq!(snapshot.path_moved_refs.len(), 2, "{:?}", snapshot.path_moved_refs);
        let originals: Vec<&str> = snapshot
            .path_moved_refs
            .iter()
            .map(|m| m.original.as_str())
            .collect();
        assert!(originals.contains(&"../../mdgo_assets/md/pic.png"));
        assert!(originals.contains(&"mdgo_assets/md/pic.png"));
        let doc = snapshot
            .documents
            .iter()
            .find(|d| d.path.ends_with("2026-12-21.md"))
            .unwrap();
        assert_eq!(doc.refs, 3);

        // 再验证顺序反过来（错误写法在前）时，正确引用也不能被误判成路径变更。
        write(
            root,
            "日记/2026-12-22.md",
            b"![bad1](../../mdgo_assets/md/pic.png)\n![ok](../mdgo_assets/md/pic.png)\n",
        );
        let snapshot2 = scan_root(root, &ScanConfig::default()).unwrap();
        let asset2 = snapshot2.files.iter().find(|f| f.path == "md/pic.png").unwrap();
        assert_eq!(asset2.ref_docs, 2); // 两篇文档各自的正确引用
        assert_eq!(asset2.ref_count, 2);
        assert_eq!(snapshot2.path_moved_refs.len(), 3);
    }

}
