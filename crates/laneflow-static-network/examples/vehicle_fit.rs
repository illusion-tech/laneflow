//! 从 LFPS 和 LFCA 生成完整的尺寸试算文本，逐行写到标准输出。

use std::{
    fs::File,
    io::{self, BufWriter, Read, Write},
    path::Path,
    process::ExitCode,
};

use laneflow_format::{FormatLimits, check_canonical_network_input, without_digest_probe};
use laneflow_static_contract::{DimensionField, DimensionLimit, PassageOrigin};
use laneflow_static_network::{
    CheckedParticipantProfileSet, SharedNetworkBuildLimits, SharedNetworkBuildOptions,
    SharedNetworkRevision, SpatialBuildOption, build_shared_network_revision,
    vehicle_fit::{Dimension, Passage, Row, Target, VehicleFitReport},
};

fn main() -> ExitCode {
    let args = std::env::args_os().skip(1).collect::<Vec<_>>();
    let [lfps, lfca] = args.as_slice() else {
        eprintln!("用法：vehicle_fit <参与者配置集.lfps> <路网.lfca>");
        return ExitCode::FAILURE;
    };
    let mut out = BufWriter::new(io::stdout().lock());
    match run(lfps.as_ref(), lfca.as_ref(), &mut out) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn read(kind: &str, path: &Path) -> Result<Vec<u8>, String> {
    let limit = FormatLimits::HARD.max_object_bytes();
    let read_error = |e| format!("无法读取 {kind} 文件 {}，{e}", path.display());
    let too_large = || format!("{kind} 文件 {} 超过 {limit} 字节", path.display());
    let file = File::open(path).map_err(read_error)?;
    if file.metadata().map_err(read_error)?.len() > limit {
        return Err(too_large());
    }
    // 文件在读取期间仍可能增长。
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

fn run(lfps: &Path, lfca: &Path, out: &mut impl Write) -> Result<(), String> {
    let (profiles, revision) = without_digest_probe(|| {
        let profiles = CheckedParticipantProfileSet::read(&read("LFPS", lfps)?, FormatLimits::HARD)
            .map_err(|e| e.to_string())?;
        let bytes = read("LFCA", lfca)?;
        let input = check_canonical_network_input(bytes.as_slice(), FormatLimits::HARD)
            .map_err(|e| format!("LFCA 检查失败，{e:?}"))?;
        let options = SharedNetworkBuildOptions::new(
            SpatialBuildOption::Omit,
            SharedNetworkBuildLimits::new(1 << 30, 1 << 30),
        );
        let revision = build_shared_network_revision(input, options)
            .map_err(|e| format!("LFCA 建网失败，{e:?}"))?;
        Ok::<_, String>((profiles, revision))
    })?;
    write_report(out, &profiles, &revision)
        .and_then(|()| out.flush())
        .map_err(|e| format!("试算报告写入失败，{e}"))
}

fn write_report(
    out: &mut impl Write,
    profiles: &CheckedParticipantProfileSet,
    revision: &SharedNetworkRevision,
) -> io::Result<()> {
    let report = VehicleFitReport::new(profiles, revision);
    let vehicles = profiles.profiles().len();
    let lanes = revision.traffic().lane_edge_count();
    let paths = revision.traffic().maneuvers().maneuver_path_count();
    writeln!(
        out,
        "只核对尺寸（毫米），不推断类别准入、路线绑定或信号放行。"
    )?;
    writeln!(
        out,
        "配置集={:x} 路网修订={:x}",
        profiles.id().as_digest(),
        revision.network_revision().as_digest()
    )?;
    writeln!(out, "车型数={vehicles} 车道边数={lanes} 机动路径数={paths}")?;
    write_results(out, report.rows(), report.passages())
}

fn write_results(
    out: &mut impl Write,
    rows: impl IntoIterator<Item = Row>,
    passages: impl IntoIterator<Item = Passage>,
) -> io::Result<()> {
    let (mut lane_pairs, mut path_pairs) = (0_u128, 0_u128);
    let (mut failed_lanes, mut failed_paths, mut violations) = (0_u128, 0_u128, 0_u128);
    for row in rows {
        let failed = row.violations().count() as u128;
        violations += failed;
        write!(out, "车型={} ", row.profile)?;
        match row.target {
            Target::LaneEdge(edge) => {
                lane_pairs += 1;
                failed_lanes += u128::from(failed != 0);
                write!(out, "车道边={edge}")?;
            }
            Target::ManeuverPath { path, edges_fit } => {
                path_pairs += 1;
                failed_paths += u128::from(failed != 0);
                write!(out, "机动路径={path}")?;
                if failed != 0 && edges_fit {
                    write!(out, "（所经各边均符合，仅路径超限）")?;
                }
            }
        }
        for dimension in row.dimensions {
            write_dimension(out, dimension)?;
        }
        writeln!(out)?;
    }
    let (mut author, mut tool) = (0_u64, 0_u64);
    for passage in passages {
        let c = passage.coverage;
        let source = match c.origin {
            PassageOrigin::Author => {
                author += 1;
                "作者声明"
            }
            PassageOrigin::Tool => {
                tool += 1;
                "工具证明"
            }
        };
        writeln!(
            out,
            "冲突通行段 流={} 冲突区={} 机动路径={} 本侧来源={source} 车宽≤{} 后轴到车头=[{},{}] 后悬=[{},{}]",
            passage.stream,
            passage.zone,
            passage.path,
            c.width_mm,
            c.front_mm[0],
            c.front_mm[1],
            c.rear_mm[0],
            c.rear_mm[1],
        )?;
    }
    writeln!(
        out,
        "汇总 车道边超限组合={failed_lanes}/{lane_pairs} 机动路径超限组合={failed_paths}/{path_pairs} 超限项={violations}/{} 通行段数={}（工具证明={tool} 作者声明={author}）",
        4 * (lane_pairs + path_pairs),
        tool + author,
    )
}

fn write_dimension(out: &mut impl Write, dimension: Dimension) -> io::Result<()> {
    let check = dimension.check;
    let name = match check.field {
        DimensionField::Width => "车宽",
        DimensionField::Front => "后轴到车头",
        DimensionField::Rear => "后悬",
        DimensionField::Length => "总长",
    };
    write!(out, " | {name}={}（", check.actual_mm)?;
    if let Some(min) = check.minimum_mm {
        write!(out, "全网下限 {min}，")?;
    }
    match dimension.tightened_from_mm {
        Some(upper) => write!(out, "路径上限从 {upper} 收紧至 {}", check.maximum_mm)?,
        None => write!(out, "局部上限 {}", check.maximum_mm)?,
    }
    let result = match check.violation().map(|error| error.limit) {
        None => "符合",
        Some(DimensionLimit::Minimum) => "低于下限",
        Some(DimensionLimit::Maximum) => "高于上限",
    };
    write!(out, "，{result}）")
}

#[cfg(test)]
mod tests {
    use super::*;
    use laneflow_static_contract::{
        DesignVehicle, PassageCoverage, StableId, StableId128, VehicleDimensions, VehicleMinimums,
    };

    const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/data");

    #[test]
    fn path_only_label_requires_a_violation_and_fitting_edges() {
        let path = StableId::from_untyped(StableId128::from_bytes([1; 16]));
        let min = VehicleMinimums {
            front_mm: 3_000,
            rear_mm: 500,
        };
        let upper = DesignVehicle {
            width_mm: 1_999,
            front_mm: 4_000,
            rear_mm: 1_500,
            length_mm: 5_000,
        };
        let row = |id, width, front, edges_fit| {
            let body = VehicleDimensions::from_parts(width, front, 500, front + 500).unwrap();
            let mut dimensions = upper.dimension_checks(min, body).map(|check| Dimension {
                check,
                tightened_from_mm: None,
            });
            dimensions[0].tightened_from_mm = Some(2_000);
            Row {
                profile: StableId::from_untyped(StableId128::from_bytes([id; 16])),
                target: Target::ManeuverPath { path, edges_fit },
                dimensions,
            }
        };
        let rows = [
            row(2, 2_000, 2_999, false), // 同时低于全网下限，所经边也不符合。
            row(3, 2_000, 3_000, true),  // 只超过路径收紧后的车宽上限。
            row(4, 1_999, 3_000, true),  // 恰好取等。
        ];
        let mut bytes = Vec::new();
        write_results(&mut bytes, rows, []).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert!(lines[0].contains("后轴到车头=2999（全网下限 3000，局部上限 4000，低于下限）"));
        assert_eq!(text.matches("仅路径超限").count(), 1);
        assert!(
            lines[1].contains("仅路径超限） | 车宽=2000（路径上限从 2000 收紧至 1999，高于上限）")
        );
        assert!(lines[2].contains("车宽=1999（路径上限从 2000 收紧至 1999，符合）"));
        assert!(lines[3].contains("机动路径超限组合=2/3 超限项=3/12"));
    }

    #[test]
    fn mixed_passage_origins_keep_their_own_ranges_even_without_vehicles() {
        let zone = StableId::from_untyped(StableId128::from_bytes([1; 16]));
        let tool = Passage {
            stream: StableId::from_untyped(StableId128::from_bytes([2; 16])),
            path: StableId::from_untyped(StableId128::from_bytes([3; 16])),
            zone,
            coverage: PassageCoverage {
                origin: PassageOrigin::Tool,
                width_mm: 2_000,
                front_mm: [3_000, 4_000],
                rear_mm: [500, 1_500],
            },
        };
        let author = Passage {
            stream: StableId::from_untyped(StableId128::from_bytes([4; 16])),
            path: StableId::from_untyped(StableId128::from_bytes([5; 16])),
            zone,
            coverage: PassageCoverage {
                origin: PassageOrigin::Author,
                width_mm: 2_100,
                front_mm: [2_900, 4_100],
                rear_mm: [400, 1_600],
            },
        };
        let mut bytes = Vec::new();
        write_results(&mut bytes, [], [tool, author]).unwrap();
        let text = String::from_utf8(bytes).unwrap();
        assert_eq!(
            text,
            format!(
                "冲突通行段 流={} 冲突区={zone} 机动路径={} 本侧来源=工具证明 车宽≤2000 后轴到车头=[3000,4000] 后悬=[500,1500]\n\
                 冲突通行段 流={} 冲突区={zone} 机动路径={} 本侧来源=作者声明 车宽≤2100 后轴到车头=[2900,4100] 后悬=[400,1600]\n\
                 汇总 车道边超限组合=0/0 机动路径超限组合=0/0 超限项=0/0 通行段数=2（工具证明=1 作者声明=1）\n",
                tool.stream, tool.path, author.stream, author.path,
            )
        );
    }

    #[test]
    fn report_identifies_both_inputs_and_each_vehicle_target_pair_in_order() {
        use laneflow_static_contract::{LaneEdgeOrdinal, ManeuverPathOrdinal};

        let data = Path::new(DATA);
        let fleet = data.join("v0.2-signalized-corridor.lfps");
        let network = data.join("v0.1-complex-junction.lfca");
        let mut out = Vec::new();
        run(&fleet, &network, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();

        let profiles =
            CheckedParticipantProfileSet::read(&std::fs::read(fleet).unwrap(), FormatLimits::HARD)
                .unwrap();
        let bytes = std::fs::read(network).unwrap();
        let input = check_canonical_network_input(bytes.as_slice(), FormatLimits::HARD).unwrap();
        assert_eq!(
            text.lines().nth(1).unwrap(),
            format!(
                "配置集={:x} 路网修订={:x}",
                profiles.id().as_digest(),
                input.network_revision().as_digest()
            )
        );

        // 从路网原始序号独立重建目标顺序，避免用报告自身的迭代结果作预期。
        let revision = build_shared_network_revision(
            input,
            SharedNetworkBuildOptions::new(
                SpatialBuildOption::Omit,
                SharedNetworkBuildLimits::new(1 << 30, 1 << 30),
            ),
        )
        .unwrap();
        let ids = revision.identity();
        let traffic = revision.traffic();
        let mut edges = (0..traffic.lane_edge_count())
            .map(|i| ids.stable_id(LaneEdgeOrdinal::from_raw(i)).unwrap())
            .collect::<Vec<_>>();
        let mut paths = (0..traffic.maneuvers().maneuver_path_count())
            .map(|i| ids.stable_id(ManeuverPathOrdinal::from_raw(i)).unwrap())
            .collect::<Vec<_>>();
        edges.sort_unstable();
        paths.sort_unstable();

        let mut pairs = text
            .lines()
            .filter_map(|line| line.split_once(" | ").map(|(pair, _)| pair));
        for vehicle in profiles.profiles() {
            let profile = vehicle.id();
            for edge in &edges {
                let expected = format!("车型={profile} 车道边={edge}");
                assert_eq!(pairs.next(), Some(expected.as_str()));
            }
            for path in &paths {
                let expected = format!("车型={profile} 机动路径={path}");
                assert_eq!(pairs.next(), Some(expected.as_str()));
            }
        }
        assert_eq!(pairs.next(), None);
    }

    #[test]
    fn counts_pairs_and_fields_separately_and_keeps_passages_independent() {
        let data = Path::new(DATA);
        let network = data.join("v0.1-complex-junction.lfca");
        let render = |fleet: &str| {
            let mut bytes = Vec::new();
            run(&data.join(fleet), &network, &mut bytes).unwrap();
            String::from_utf8(bytes).unwrap()
        };
        let mixed = render("v0.2-signalized-corridor.lfps");
        assert_eq!(mixed, render("v0.2-signalized-corridor.lfps"));
        assert!(mixed.contains("车型数=2 车道边数=39 机动路径数=13"));
        assert!(mixed.contains("车道边超限组合=39/78 机动路径超限组合=13/26 超限项=208/416"));
        assert_eq!(mixed.matches("高于上限").count(), 208);
        assert_eq!(mixed.matches("本侧来源=作者声明").count(), 10);
        assert!(mixed.contains("通行段数=10（工具证明=0 作者声明=10）"));
        let single = render("v0.1-complex-junction.lfps");
        assert!(single.contains("车道边超限组合=0/39 机动路径超限组合=0/13 超限项=0/208"));
        assert!(
            mixed
                .lines()
                .filter(|s| s.starts_with("冲突通行段 "))
                .eq(single.lines().filter(|s| s.starts_with("冲突通行段 ")))
        );
    }

    #[test]
    fn missing_or_invalid_objects_never_start_a_report() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let broken = dir.path().join("truncated");
        std::fs::write(&broken, b"LFPS").unwrap();
        let files = Path::new(DATA);
        let profiles = files.join("v0.1-complex-junction.lfps");
        let network = files.join("v0.1-complex-junction.lfca");
        for bad in [&missing, &broken] {
            for (fleet, road, kind) in [(bad, &network, "LFPS"), (&profiles, bad, "LFCA")] {
                let mut out = Vec::new();
                assert!(run(fleet, road, &mut out).unwrap_err().contains(kind));
                assert!(out.is_empty());
            }
        }
    }
}
