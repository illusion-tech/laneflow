use super::*;
use crate::road_editing::*;
use crate::{GeometryAccuracyProfile, GeometryDirectionProfile};

const DOCUMENT: &str = "regions";
const FRAME: &str = "frame-001";
/// 与 [`FRAME`] 等长；写明当前命名空间的引用由字段检查拒绝。
const SELF_QUALIFIED_FRAME: &str = "city::fra";

/// 写出只含一个坐标框架和若干冲突区域的来源；区域引用路口 `j` 的各冲突区，由构建器按引用排序。
fn regions_source(limits: &CompileProfile, zone_keys: &[String]) -> Vec<u8> {
    let header = RoadEditingModuleHeader::try_new(
        crate::road_editing::NetworkVehicleDesign::PASSENGER,
        "city",
        DOCUMENT,
        vec!["base".into()],
        RoadEditingProvenance::direct("conflict zone regions").unwrap(),
    )
    .unwrap();
    let mut builder = RoadEditingSourceModuleBuilder::new(
        header,
        GeometryAccuracyProfile::Balanced5Cm,
        GeometryDirectionProfile::Balanced2Deg,
        limits,
    )
    .unwrap();
    builder
        .add_declaration(RoadEditingDeclaration::CanonicalFrame(
            CanonicalFrameInput::try_new(FRAME).unwrap(),
        ))
        .unwrap();
    for key in zone_keys {
        builder
            .add_conflict_zone_region(
                ConflictZoneRegionInput::try_new(
                    ConflictZoneReference::owner_scoped(vec!["j".into()], key.as_str()).unwrap(),
                    CanonicalFrameReference::local(FRAME).unwrap(),
                    -1.0,
                    1.0,
                    [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0)]
                        .into_iter()
                        .map(|(x, z)| RoadEditingPoint2::try_new(x, z).unwrap())
                        .collect(),
                )
                .unwrap(),
            )
            .unwrap();
    }
    RoadEditingSourceWriter::new(limits)
        .write(builder.finish().unwrap())
        .unwrap()
        .as_bytes()
        .to_vec()
}

fn root(bytes: &[u8]) -> wire::RoadEditingSource<'_> {
    wire::size_prefixed_root_as_road_editing_source(bytes).unwrap()
}

/// 以等长文本改写一处借用字符串，绕过来源构建器已有的重复与命名空间检查。
fn overwrite(
    bytes: &mut [u8],
    select: impl Fn(wire::RoadEditingSource<'_>) -> &str,
    replacement: &str,
) {
    let current = select(root(bytes));
    assert_eq!(current.len(), replacement.len());
    let start = bytes.subslice_range(current.as_bytes()).unwrap().start;
    bytes[start..start + replacement.len()].copy_from_slice(replacement.as_bytes());
}

#[test]
fn region_diagnostics_match_the_pairwise_order() {
    const SHORT: [&str; 2] = ["j>a", "j>b"];
    const LONG: [&str; 5] = [
        "city::j>a",
        "city::j>b",
        "base::j>a",
        "j>zone-01",
        "j>zone-02",
    ];
    let limits = CompileProfile::single_network_10k_stable_entities();
    // 省略与写明命名空间的写法不等长；构建器按引用排序，初始键须在排序后仍长短交替。
    let source = regions_source(&limits, &["a", "long-01", "s", "zone-02"].map(String::from));
    let initial: Vec<_> = root(&source)
        .conflict_zone_regions()
        .iter()
        .map(|region| region.conflict_zone().len())
        .collect();
    assert_eq!(initial, [3, 9, 3, 9]);

    let mut duplicates = 0;
    for choice in 0..SHORT.len() * LONG.len() * SHORT.len() * LONG.len() {
        let zones = [
            SHORT[choice % 2],
            LONG[choice / 2 % 5],
            SHORT[choice / 10 % 2],
            LONG[choice / 20],
        ];
        // `invalid_frame` 为 4 时没有区域带无效坐标框架。
        for invalid_frame in 0..=zones.len() {
            let mut bytes = source.clone();
            for (index, zone) in zones.into_iter().enumerate() {
                overwrite(
                    &mut bytes,
                    |root| root.conflict_zone_regions().get(index).conflict_zone(),
                    zone,
                );
            }
            if invalid_frame < zones.len() {
                overwrite(
                    &mut bytes,
                    |root| {
                        root.conflict_zone_regions()
                            .get(invalid_frame)
                            .canonical_frame()
                    },
                    SELF_QUALIFIED_FRAME,
                );
            }

            // 逐项核对的顺序：先与前面各项查重，再检查本项的冲突区引用和坐标框架引用。
            let expected = (0..zones.len()).find_map(|index| {
                let zone = zones[index];
                if zones[..index]
                    .iter()
                    .any(|previous| references_equal(previous, zone, "city"))
                {
                    Some((
                        "conflictZoneRegions.conflictZone",
                        RoadEditingInputViolation::DuplicateValue,
                    ))
                } else if zone.starts_with("city::") {
                    Some((
                        "conflictZoneRegion.conflictZone",
                        RoadEditingInputViolation::InvalidCombination,
                    ))
                } else if index == invalid_frame {
                    Some((
                        "conflictZoneRegion.canonicalFrame",
                        RoadEditingInputViolation::InvalidCombination,
                    ))
                } else {
                    None
                }
            });
            duplicates += usize::from(matches!(
                expected,
                Some((_, RoadEditingInputViolation::DuplicateValue))
            ));
            let actual = preflight_source(root(&bytes), &limits, DOCUMENT, 0).err();
            assert_eq!(
                actual.map(|error| format!("{error:?}")),
                expected.map(|(field, violation)| format!(
                    "{:?}",
                    semantic_error(field, violation, DOCUMENT)
                )),
                "{zones:?}, invalid frame at {invalid_frame}"
            );
        }
    }
    assert!(duplicates > 0);
}

#[test]
fn region_index_is_part_of_the_preflight_plan() {
    let limits = CompileProfile::single_network_10k_stable_entities();
    let zone_keys: Vec<_> = (0..64).map(|index| format!("zone-{index:02}")).collect();
    let bytes = regions_source(&limits, &zone_keys);
    let peak = preflight_source(root(&bytes), &limits, DOCUMENT, 0)
        .unwrap()
        .preflight_peak_scratch_bytes();
    assert_eq!(
        peak,
        (zone_keys.len() * core::mem::size_of::<((&str, &str), usize)>()) as u64
    );

    let short = limits.with_test_admission_limit(
        CompileLimitDimension::CompilerControlledLiveBytes,
        u32::try_from(peak - 1).unwrap(),
    );
    let error = preflight_source(root(&bytes), &short, DOCUMENT, 0).unwrap_err();
    assert!(matches!(
        error.diagnostics()[0].payload(),
        crate::DiagnosticPayload::CompileLimitExceeded {
            dimension: CompileLimitDimension::CompilerControlledLiveBytes,
            ..
        }
    ));
}
