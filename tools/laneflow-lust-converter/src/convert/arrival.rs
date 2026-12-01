//! LuST 到达位置的 G1 对照。只取来源坐标，物理切边还须由编译器验收。

use twox_hash::XxHash3_64;

/// 规范弦须长于 100 mm，单格最少容纳两段各 101 mm 的整数来源长度。
const MIN_CELL_MM: u32 = 202;

pub(super) fn arrival_key(vehicle: &str) -> u64 {
    let mut bytes = b"LF-REAL-LUST-ARRIVAL-v1\0".to_vec();
    bytes.extend_from_slice(vehicle.as_bytes());
    XxHash3_64::oneshot_with_seed(0, &bytes)
}

pub(super) fn station_mm(key: u64, length_mm: u32) -> Option<u32> {
    let cells = length_mm / MIN_CELL_MM;
    if cells == 0 {
        return None;
    }
    let cell = (u128::from(key >> 11) * u128::from(cells)) >> 53;
    let middle = (2 * cell + 1) * u128::from(length_mm) / (2 * u128::from(cells));
    u32::try_from(middle).ok()
}

#[test]
fn shortest_cells_and_extreme_draws_stay_clear_of_both_ends() {
    for key in [0, 1 << 63, u64::MAX] {
        assert_eq!(station_mm(key, 201), None, "no interior cell for {key}");
        assert_eq!(station_mm(key, 202), Some(101), "one cell for {key}");
    }
    assert_eq!(station_mm(0, 405), Some(101), "first of two cells");
    assert_eq!(station_mm(u64::MAX, 405), Some(303), "last of two cells");
}

#[test]
fn arrival_draws_match_reference_vectors() {
    for (vehicle, key, cut) in [
        ("1", 0xc126_a43e_916a_1b0b, 15_050),
        ("veh_000001", 0x6254_e021_593d_bce0, 7_777),
        ("车辆-1", 0x1e1b_839f_8d3f_ec33, 2_323),
    ] {
        assert_eq!(arrival_key(vehicle), key, "reference XXH3 for {vehicle}");
        assert_eq!(station_mm(key, 20_000), Some(cut), "20 m for {vehicle}");
    }
}
