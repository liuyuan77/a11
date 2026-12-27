//! 「IT 本地库全部设备 → 设备信息登记表.xlsx」映射与写出。
//!
//! 归属 IT 资源插件 it_owner（一资源一插件），A11桌面只弹保存框并经 IPC 下发 IT 资源目录
//! 与目标路径；读库、映射与写表均在插件进程内完成。
//! 输入为 `a11::it_flow::list_local_devices` 产出的设备行 JSON，21 列样式与配色见
//! [`crate::ledger_xlsx`]。

use serde_json::Value;

use crate::ledger_xlsx::{self, blank, list, marked, CellMark, LEDGER_COLUMNS};

/// 把 IT 本地库设备行映射到 21 列「设备信息登记表.xlsx」。
/// 颜色口径：空/未知/无=淡红，品牌及型号=淡黄（需复核），其余=白。
pub fn ledger_rows(devices: &[Value]) -> Vec<Vec<(String, CellMark)>> {
    let get = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    devices
        .iter()
        .enumerate()
        .map(|(i, r)| {
            let cpu_hex = get(r, "cpu")
                .parse::<i64>()
                .map(a11::util::cpu_i64_to_hex)
                .unwrap_or_default();
            let row = vec![
                ((i + 1).to_string(), CellMark::Normal),                 // no：已确认设备填序号
                marked(get(r, "asset_no")),                             // asset_no
                marked(get(r, "terminal_kind")),                        // device_name
                marked(get(r, "owner")),                                // owner（责任人 id）
                {
                    let brand = get(r, "brand_model");
                    if brand.is_empty() { blank() } else { (brand, CellMark::Warn) }
                },                                                       // brand_model 需复核
                marked(get(r, "cpu_model")),                            // cpu（可读型号）
                marked(get(r, "memory")),                               // memory
                marked(get(r, "gpu")),                                  // gpu
                marked(get(r, "disk_capacity")),                        // disk_capacity
                marked(list(&get(r, "disk_serial_set"))),               // disk_serial_set
                marked(list(&get(r, "mac_set"))),                       // mac_set
                marked(get(r, "os_version")),                           // os_version
                marked(get(r, "os_install_time")),                      // os_install_time
                marked(get(r, "security_level")),                       // security_level
                marked(get(r, "usage")),                                // usage
                marked(get(r, "location")),                             // location
                marked(get(r, "usage_state")),                          // usage_state
                marked(get(r, "purchase_date")),                        // purchase_date
                marked(get(r, "machine_guid")),                         // software_id
                marked(get(r, "system_uuid")),                          // hardware_id
                marked(cpu_hex),                                         // processor_id
            ];
            assert_eq!(row.len(), LEDGER_COLUMNS.len(), "登记表列数必须与 LEDGER_COLUMNS 一致");
            row
        })
        .collect()
}

/// 按 21 列样式写出 IT 本地库全部设备台账。
pub fn export_devices_ledger(devices: &[Value], path: &str) -> Result<(), String> {
    ledger_xlsx::save_ledger_xlsx(&ledger_rows(devices), path)
        .map_err(|e| format!("{e:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ledger_rows_match_columns() {
        let devices = vec![serde_json::json!({
            "id": "12345",
            "asset_no": "ZC-001",
            "terminal_kind": "台式机",
            "owner": "11",
            "brand_model": "LENOVO V14",
            "cpu_model": "i5-4590",
            "cpu": "123456789012345",
            "memory": "8GB",
            "gpu": "Intel HD 4600",
            "disk_capacity": "1TB",
            "disk_serial_set": "WD-123",
            "mac_set": "AA-BB-CC-DD-EE-FF",
            "os_version": "Win10",
            "os_install_time": "2026-12-20 05:08:47",
            "security_level": "互联网",
            "usage": "办公",
            "location": "合肥分院",
            "usage_state": "在用",
            "purchase_date": "",
            "machine_guid": "11111111-2222-3333-4444-555555555555",
            "system_uuid": "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee",
        })];
        let rows = ledger_rows(&devices);
        assert_eq!(rows.len(), 1);
        let r = &rows[0];
        assert_eq!(r.len(), LEDGER_COLUMNS.len());
        assert_eq!(r[0].0, "1");
        assert_eq!(r[2].0, "台式机");
        assert_eq!(r[4].1, CellMark::Warn);
        assert_eq!(r[10].0, "AA-BB-CC-DD-EE-FF");
        assert_eq!(r[17].1, CellMark::Missing);
        assert_eq!(r[18].0, "11111111-2222-3333-4444-555555555555");
        assert!(!r[20].0.is_empty(), "ProcessorId 应还原为 hex");
    }
}
