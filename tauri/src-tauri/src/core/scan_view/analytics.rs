//! Dashboard statistics and chart-ready aggregates computed from the
//! backend-owned snapshot. No full file list crosses IPC for these views.

use std::collections::{BTreeMap, HashMap, VecDeque};

use chrono::{Datelike, Local, TimeZone};
use serde::Serialize;

use super::classifier;
use super::model::{ns_to_ms, NodeId, RootIndex};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardActivity {
    pub time: i64,
    pub name: String,
    pub path: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardDayFile {
    pub name: String,
    pub path: String,
    pub ctime_ms: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardDirStatsNode {
    pub name: String,
    pub size: u64,
    pub size_str: String,
    pub file_num: u64,
    pub children: Vec<DashboardDirStatsNode>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardStatsDto {
    pub generation: u64,
    pub today_edit: u64,
    pub deleted_count: u64,
    pub year: i32,
    pub month_data: BTreeMap<String, u64>,
    pub month_create_trend: BTreeMap<String, u64>,
    pub type_map: BTreeMap<String, u64>,
    pub doc_ext_map: BTreeMap<String, u64>,
    pub file_size_range_map: BTreeMap<String, u64>,
    pub heatmap_month_data: BTreeMap<String, u64>,
    pub heatmap_files_by_date: BTreeMap<String, Vec<DashboardDayFile>>,
    pub heatmap_count_by_date: BTreeMap<String, u64>,
    pub sorted_by_mtime_top10: Vec<DashboardActivity>,
    pub doc_count: u64,
    pub code_count: u64,
    pub img_count: u64,
    pub folder_tree: DashboardDirStatsNode,
}

fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return "0 B".to_string();
    }
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0usize;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{} B", bytes)
    } else {
        format!("{:.2} {}", value, UNITS[unit])
    }
}

pub fn dashboard_stats(index: &RootIndex) -> DashboardStatsDto {
    let now = Local::now();
    let year = now.year();
    let today_start = now
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).single())
        .map(|dt| dt.timestamp_millis())
        .unwrap_or(0);
    let tomorrow_start = today_start + 86_400_000;

    let mut today_edit = 0u64;
    let mut deleted_count = 0u64;
    let mut month_data: BTreeMap<String, u64> = BTreeMap::new();
    let mut month_create_trend: BTreeMap<String, u64> = BTreeMap::new();
    let mut type_map: BTreeMap<String, u64> = BTreeMap::new();
    let mut doc_ext_map: BTreeMap<String, u64> = BTreeMap::new();
    let mut heatmap_month_data: BTreeMap<String, u64> = BTreeMap::new();
    let mut heatmap_files_by_date: BTreeMap<String, Vec<DashboardDayFile>> = BTreeMap::new();
    let mut heatmap_count_by_date: BTreeMap<String, u64> = BTreeMap::new();
    let mut file_size_range_map: BTreeMap<String, u64> = [
        "0-1KB",
        "1-10KB",
        "10-100KB",
        "100KB-1MB",
        "1-10MB",
        "10MB+",
    ]
    .into_iter()
    .map(|k| (k.to_string(), 0u64))
    .collect();
    let mut doc_count = 0u64;
    let mut code_count = 0u64;
    let mut img_count = 0u64;
    let mut all_for_top: Vec<(i64, String, String, NodeId)> = Vec::new();

    for file in index.iter_files() {
        let create_ms = ns_to_ms(file.ctime_ns);
        let edit_ms = ns_to_ms(file.mtime_ns);
        let Some(create_dt) = Local.timestamp_millis_opt(create_ms).single() else {
            continue;
        };
        let create_date_key = format!(
            "{:04}-{:02}-{:02}",
            create_dt.year(),
            create_dt.month(),
            create_dt.day()
        );
        let is_deleted = file.rel_path == "mdgo_trash"
            || file.rel_path.starts_with("mdgo_trash/");
        let day_ref = DashboardDayFile {
            name: file.name.clone(),
            path: file.rel_path.clone(),
            ctime_ms: create_ms,
        };
        all_for_top.push((edit_ms, file.name.clone(), file.rel_path.clone(), file.id));

        if is_deleted {
            deleted_count += 1;
            continue;
        }
        heatmap_files_by_date
            .entry(create_date_key.clone())
            .or_default()
            .push(day_ref);
        if edit_ms >= today_start && edit_ms < tomorrow_start {
            today_edit += 1;
        }
        *heatmap_count_by_date.entry(create_date_key).or_insert(0) += 1;
        if create_dt.year() == year {
            let date_str = format!("{}-{}", create_dt.month(), create_dt.day());
            *month_data.entry(date_str.clone()).or_insert(0) += 1;
            *heatmap_month_data.entry(date_str).or_insert(0) += 1;
            let month_key = format!("{:04}-{:02}", create_dt.year(), create_dt.month());
            *month_create_trend.entry(month_key).or_insert(0) += 1;
        }

        let category = classifier::category(&file.ext);
        *type_map.entry(category.to_string()).or_insert(0) += 1;

        let size = file.size;
        let bucket = if size < 1024 {
            "0-1KB"
        } else if size < 10 * 1024 {
            "1-10KB"
        } else if size < 100 * 1024 {
            "10-100KB"
        } else if size < 1024 * 1024 {
            "100KB-1MB"
        } else if size < 10 * 1024 * 1024 {
            "1-10MB"
        } else {
            "10MB+"
        };
        *file_size_range_map.entry(bucket.to_string()).or_insert(0) += 1;

        let ext_lower = file.ext.to_lowercase();
        if classifier::is_document(&ext_lower) {
            doc_count += 1;
            *doc_ext_map.entry(file.ext.clone()).or_insert(0) += 1;
        } else if classifier::is_code(&ext_lower) {
            code_count += 1;
        } else if classifier::is_image(&ext_lower) {
            img_count += 1;
        }
    }

    for files in heatmap_files_by_date.values_mut() {
        files.sort_by(|a, b| b.ctime_ms.cmp(&a.ctime_ms));
        files.truncate(10);
    }
    all_for_top.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(&b.2)));
    let sorted_by_mtime_top10 = all_for_top
        .into_iter()
        .take(10)
        .map(|(time, name, path, _)| DashboardActivity { time, name, path })
        .collect();

    // Directory aggregate tree: one bottom-up pass over the already-built
    // parent relation. This is O(N + D), not O(N * depth).
    let mut order: Vec<NodeId> = Vec::with_capacity(index.iter_dirs().size_hint().0);
    let mut queue = VecDeque::from([0u32]);
    while let Some(id) = queue.pop_front() {
        order.push(id);
        if let Some(dir) = index.dir_node(id) {
            for child in dir.children.values() {
                if index.dir_node(*child).is_some() {
                    queue.push_back(*child);
                }
            }
        }
    }
    let mut dir_sizes: HashMap<NodeId, u64> = HashMap::new();
    let mut dir_counts: HashMap<NodeId, u64> = HashMap::new();
    for file in index.iter_files() {
        *dir_sizes.entry(file.parent).or_insert(0) += file.size;
        *dir_counts.entry(file.parent).or_insert(0) += 1;
    }
    for id in order.iter().rev() {
        if *id == 0 {
            continue;
        }
        let Some(dir) = index.dir_node(*id) else {
            continue;
        };
        let Some(parent_id) = dir.parent else {
            continue;
        };
        let size = *dir_sizes.get(id).unwrap_or(&0);
        let count = *dir_counts.get(id).unwrap_or(&0);
        *dir_sizes.entry(parent_id).or_insert(0) += size;
        *dir_counts.entry(parent_id).or_insert(0) += count;
    }

    fn build_dir_node(
        index: &RootIndex,
        id: NodeId,
        dir_sizes: &HashMap<NodeId, u64>,
        dir_counts: &HashMap<NodeId, u64>,
    ) -> DashboardDirStatsNode {
        let Some(dir) = index.dir_node(id) else {
            return DashboardDirStatsNode {
                name: String::new(),
                size: 0,
                size_str: "0 B".into(),
                file_num: 0,
                children: Vec::new(),
            };
        };
        let size = *dir_sizes.get(&id).unwrap_or(&0);
        let children = dir
            .children
            .values()
            .filter_map(|child| {
                index
                    .dir_node(*child)
                    .map(|_| build_dir_node(index, *child, dir_sizes, dir_counts))
            })
            .collect();
        DashboardDirStatsNode {
            name: dir.name.clone(),
            size,
            size_str: format_size(size),
            file_num: *dir_counts.get(&id).unwrap_or(&0),
            children,
        }
    }
    let folder_tree = build_dir_node(index, 0, &dir_sizes, &dir_counts);

    DashboardStatsDto {
        generation: index.generation,
        today_edit,
        deleted_count,
        year,
        month_data,
        month_create_trend,
        type_map,
        doc_ext_map,
        file_size_range_map,
        heatmap_month_data,
        heatmap_files_by_date,
        heatmap_count_by_date,
        sorted_by_mtime_top10,
        doc_count,
        code_count,
        img_count,
        folder_tree,
    }
}

/// Local-date buckets of file edit times for the Timeline heatmap.
pub fn mtime_date_counts(index: &RootIndex) -> BTreeMap<String, u64> {
    let mut counts: BTreeMap<String, u64> = BTreeMap::new();
    for file in index.iter_files() {
        let mtime_ms = ns_to_ms(file.mtime_ns);
        let Some(dt) = Local.timestamp_millis_opt(mtime_ms).single() else {
            continue;
        };
        let key = format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day());
        *counts.entry(key).or_insert(0) += 1;
    }
    counts
}
