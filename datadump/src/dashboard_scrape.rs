use std::{io, path::Path};
use ahash::HashMap;
use kitchen_sink::SemVer;

pub async fn refresh_usage(path: &Path) -> Result<(), anyhow::Error> {
    let url = "https://p.datadoghq.com/dashboard/shared_widget_update/3a172e20-e9e1-11ed-80e3-da7ad0900002-973f4c1011257befa8598303217bfe3a/3303264091969212?preferred_time_frame=1w";
    let json = reqwest::get(url).await?.error_for_status()?.text().await?;
    let data = scrap(&json).ok_or_else(|| anyhow::format_err!("Can't find data in JSON\n{json}"))?;
    dump_csv(path, &data)?;
    Ok(())
}

fn dump_csv(path: &Path, data: &HashMap<(u16, bool), u64>) -> io::Result<()> {
    let csv: String = data.iter().map(|((ver, is_nightly), cnt)| {
        format!("{},{},{}\n", ver, if *is_nightly { "n" } else { "" }, cnt)
    }).collect();
    std::fs::write(path, csv)
}

fn scrap(data: &str) -> Option<HashMap<(u16, bool), u64>> {
    let data: serde_json::Value = serde_json::from_str(data).unwrap();
    let mut labels = Vec::new();
    for c in columns_iter(&data) {
        let name = c.get("name").and_then(|n| n.as_str()).unwrap_or_default();
        if name == "cargo.version" {
            labels = c.get("values").and_then(|v| v.as_array()).into_iter().flat_map(|a| {
                a.iter().filter_map(|v| v.as_array()?.get(0)?.as_str())
            }).collect();
        } else {
            let values: Vec<_> = c.get("values").and_then(|v| v.as_array()).into_iter().flat_map(|a| {
                a.iter().filter_map(|v| v.as_f64())
            }).collect();

            if values.len() != labels.len() {
                continue;
            }

            let mut out = HashMap::with_capacity_and_hasher(values.len(), Default::default());
            for (ver, cnt) in labels.iter().copied().zip(values.iter().copied()) {
                let is_nightly = ver.contains("nightly");
                let ver: Option<u16> = ver.split('.').nth(1).and_then(|v| v.parse().ok());
                if let Some(ver) = ver {
                    *out.entry((ver, is_nightly)).or_insert(0u64) += cnt as u64;
                }
            }
            return Some(out);
        }
    }
    None
}

fn columns_iter(data: &serde_json::Value) -> impl Iterator<Item=&serde_json::Value> {
    data.get("responses").and_then(|r| r.as_object()).into_iter().flat_map(|r| r.values())
        .filter_map(|r| r.as_array()).flat_map(|a| a.iter())
        .filter_map(|a| a.get("data")?.as_array())
        .flat_map(|d| d.iter())
        .filter_map(|a| a.get("attributes")?.get("columns")?.as_array())
        .flat_map(|d| d.iter())
}
