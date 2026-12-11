//! 全网几何候选的诊断统计。只供测试使用：不经来源控制前检，逐个来源组运行规划器，
//! 统计每条机动能否取得满足几何资格的连接。

use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::atomic::{AtomicUsize, Ordering},
};

use laneflow_compiler::GeometryDirectionProfile;

use super::{
    NetworkRegenerationSource, RegenerationBudgets, SearchConstraints, SourceWindowBaseline,
    SpatialPackage, TrafficPackage,
};

/// 机动按进出车道端向的夹角分类，阈值 30°。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum Turn {
    Straight,
    Left,
    Right,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum MissingReason {
    /// 所属路口在规划前即被拒绝，其全部机动都没有连接。
    Owner(String),
    /// 进出车道上的到达站位或原窗口不给接点留位置。
    Attachment(String),
    /// 候选都未通过。四项依次为中心线越出可用路面、未能证明、输入无效和额度用尽的次数。
    Candidates([usize; 4]),
}

#[derive(Clone, Debug)]
pub(crate) struct Missing {
    pub(crate) owner: String,
    pub(crate) path_id: String,
    pub(crate) turn: Turn,
    pub(crate) reason: MissingReason,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct GeometrySurvey {
    pub(crate) groups: usize,
    pub(crate) complete_groups: usize,
    pub(crate) owners: usize,
    pub(crate) paths: usize,
    pub(crate) planned: usize,
    pub(crate) by_turn: BTreeMap<Turn, [usize; 2]>,
    pub(crate) missing: Vec<Missing>,
}

thread_local! {
    static REQUEST: RefCell<Option<Vec<GeometryDirectionProfile>>> = const { RefCell::new(None) };
    static RESULT: RefCell<Vec<(GeometryDirectionProfile, GeometrySurvey)>> =
        const { RefCell::new(Vec::new()) };
}

/// 让本线程上的下一次全网转换在规划之前按给定方向档各做一次统计。
pub(crate) fn request(directions: &[GeometryDirectionProfile]) {
    REQUEST.with(|slot| *slot.borrow_mut() = Some(directions.to_vec()));
}

/// 取走本线程上最近一次转换留下的统计。
pub(crate) fn take() -> Vec<(GeometryDirectionProfile, GeometrySurvey)> {
    RESULT.with(|slot| std::mem::take(&mut *slot.borrow_mut()))
}

/// 转换在全网规划之前调用。没有请求时不做任何事。
pub(crate) fn observe(
    planner: &NetworkRegenerationSource<'_>,
    original: (&TrafficPackage, &SpatialPackage),
) {
    let Some(directions) = REQUEST.with(|slot| slot.borrow_mut().take()) else {
        return;
    };
    let surveys = directions
        .into_iter()
        .map(|direction| (direction, survey(planner, original, direction)))
        .collect();
    RESULT.with(|slot| *slot.borrow_mut() = surveys);
}

fn turn_of(entry: &crate::sumo::SumoLane, exit: &crate::sumo::SumoLane) -> Turn {
    let direction = |shape: &[(crate::sumo::ExactDecimal, crate::sumo::ExactDecimal)],
                     last: bool| {
        let (a, b) = if last {
            (shape[shape.len() - 2], shape[shape.len() - 1])
        } else {
            (shape[0], shape[1])
        };
        let value = |v: crate::sumo::ExactDecimal| v.to_f64().unwrap_or(f64::NAN);
        [value(b.0) - value(a.0), value(b.1) - value(a.1)]
    };
    let from = direction(&entry.shape, true);
    let to = direction(&exit.shape, false);
    let cross = from[0] * to[1] - from[1] * to[0];
    let dot = from[0] * to[0] + from[1] * to[1];
    if cross.atan2(dot).abs() < 30.0_f64.to_radians() {
        Turn::Straight
    } else if cross > 0.0 {
        Turn::Left
    } else {
        Turn::Right
    }
}

fn survey(
    planner: &NetworkRegenerationSource<'_>,
    original: (&TrafficPackage, &SpatialPackage),
    direction: GeometryDirectionProfile,
) -> GeometrySurvey {
    let scope = planner.scope().expect("source scope");
    let components = scope.components(&BTreeSet::new()).expect("source groups");
    let groups: Vec<_> = components.values().collect();
    let baseline =
        SourceWindowBaseline::collect(original, planner.source, direction).expect("source windows");
    let windows = baseline.required_extents();
    let sites = planner
        .departure_arrival_sites(&scope)
        .expect("arrival sites");
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map_or(1, usize::from);
    // 每个来源组独立规划并使用各自的额度，结果与线程数和完成顺序无关。
    let rows: Vec<(usize, GeometrySurvey)> = std::thread::scope(|threads| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                threads.spawn(|| {
                    let mut rows = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(group) = groups.get(index) else {
                            break;
                        };
                        let mut part = GeometrySurvey {
                            groups: 1,
                            ..GeometrySurvey::default()
                        };
                        let mut budgets = RegenerationBudgets::default();
                        for owner in &group.owner_ids {
                            let paths: Vec<_> = scope.owners[owner]
                                .path_ids
                                .iter()
                                .map(String::as_str)
                                .collect();
                            part.owners += 1;
                            part.paths += paths.len();
                            let (turns, result) = match planner.owner_input(&scope, owner) {
                                Ok(mut input) => {
                                    input.keep_source_windows(&windows);
                                    let turns: BTreeMap<_, _> = input
                                        .maneuvers
                                        .iter()
                                        .map(|row| {
                                            (row.path.id.clone(), turn_of(row.entry, row.exit))
                                        })
                                        .collect();
                                    let result = input.survey(
                                        planner.network,
                                        direction,
                                        &paths,
                                        SearchConstraints::new(&sites, &mut budgets),
                                    );
                                    (turns, result)
                                }
                                Err(error) => (BTreeMap::new(), Err(error)),
                            };
                            for &path in &paths {
                                // 路口整体被拒绝时可能取不到端向，归入直行。
                                let turn = turns.get(path).copied().unwrap_or(Turn::Straight);
                                let slot = part.by_turn.entry(turn).or_default();
                                slot[1] += 1;
                                let reason = match &result {
                                    Ok(missing) => missing.iter().find(|(id, _)| *id == path).map(
                                        |(_, reason)| match reason {
                                            Ok(counts) => MissingReason::Candidates(*counts),
                                            Err(message) => {
                                                MissingReason::Attachment(message.clone())
                                            }
                                        },
                                    ),
                                    Err(error) => Some(MissingReason::Owner(error.to_string())),
                                };
                                match reason {
                                    Some(reason) => part.missing.push(Missing {
                                        owner: owner.clone(),
                                        path_id: path.to_owned(),
                                        turn,
                                        reason,
                                    }),
                                    None => {
                                        slot[0] += 1;
                                        part.planned += 1;
                                    }
                                }
                            }
                        }
                        part.complete_groups = usize::from(part.planned == part.paths);
                        rows.push((index, part));
                    }
                    rows
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("survey worker"))
            .collect()
    });
    let mut rows = rows;
    rows.sort_by_key(|(index, _)| *index);
    let mut total = GeometrySurvey::default();
    for (_, part) in rows {
        total.groups += part.groups;
        total.complete_groups += part.complete_groups;
        total.owners += part.owners;
        total.paths += part.paths;
        total.planned += part.planned;
        for (turn, [planned, paths]) in part.by_turn {
            let slot = total.by_turn.entry(turn).or_default();
            slot[0] += planned;
            slot[1] += paths;
        }
        total.missing.extend(part.missing);
    }
    total
}

mod tests {
    use std::{collections::BTreeSet, env, fmt::Write as _, fs, path::PathBuf};

    use laneflow_compiler::GeometryDirectionProfile;

    use super::{GeometrySurvey, MissingReason, request, take};
    use crate::{
        config::{Delivery, DirectionProfile, SourceShapeRecovery},
        convert::{inputs::VerifiedInputs, topology::convert_static_with_due},
        source::verify_source_dir,
    };

    /// 因车道上没有可用接点而缺连接的机动数，以及它们所在的路口数。
    fn attachment_rejections(survey: &GeometrySurvey) -> (usize, usize) {
        let rows: Vec<_> = survey
            .missing
            .iter()
            .filter(|row| matches!(row.reason, MissingReason::Attachment(_)))
            .collect();
        let owners: BTreeSet<_> = rows.iter().map(|row| row.owner.as_str()).collect();
        (rows.len(), owners.len())
    }

    fn listing(survey: &GeometrySurvey) -> String {
        let mut text = String::from("owner\tpath\tturn\treason\n");
        for row in &survey.missing {
            let reason = match &row.reason {
                MissingReason::Owner(message) => format!("owner: {message}"),
                MissingReason::Attachment(message) => format!("attachment: {message}"),
                MissingReason::Candidates([outside, unproven, invalid, work_limit]) => format!(
                    "candidates: outside={outside} unproven={unproven} invalid={invalid} work_limit={work_limit}"
                ),
            };
            writeln!(
                text,
                "{}\t{}\t{:?}\t{reason}",
                row.owner, row.path_id, row.turn
            )
            .expect("write to string");
        }
        text
    }

    /// 固定来源上各方向档的几何候选覆盖。设置 `LUST_GEOMETRY_SURVEY_DIR` 时，把没有取得
    /// 连接的机动逐条写到该目录，供分析使用。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_geometry_coverage() {
        let source = PathBuf::from(env::var_os("LUST_SOURCE_DIR").expect("source"));
        let verified = verify_source_dir(&source).expect("verified LuST source");
        let mut inputs = VerifiedInputs::read(
            &verified,
            Delivery::Executable,
            DirectionProfile::Balanced2Deg,
            SourceShapeRecovery::Strict,
        )
        .expect("source inputs");
        inputs.options.regenerate_junction_geometry = true;
        request(&[
            GeometryDirectionProfile::Compact5Deg,
            GeometryDirectionProfile::Balanced2Deg,
        ]);
        let error = convert_static_with_due(
            &inputs.network,
            &inputs.signals,
            &inputs.profiles,
            &inputs.vehicles,
            &inputs.options,
            inputs.source,
        )
        .expect_err("source control checks still stop the formal conversion")
        .to_string();
        assert!(
            error.contains("14098 maneuvers across 1994 junctions"),
            "{error}"
        );
        let surveys = take();
        let [(_, compact), (_, balanced)] = surveys.as_slice() else {
            panic!("one survey per requested direction profile");
        };
        for (name, survey) in [("5deg", compact), ("2deg", balanced)] {
            eprintln!(
                "{name}: {} of {} maneuvers, {} of {} groups complete, by turn {:?}, without attachment {:?}",
                survey.planned,
                survey.paths,
                survey.complete_groups,
                survey.groups,
                survey.by_turn,
                attachment_rejections(survey),
            );
            assert_eq!((survey.owners, survey.paths), (1_994, 14_098));
            assert_eq!(survey.groups, 1_992);
            assert_eq!(survey.planned + survey.missing.len(), survey.paths);
            if let Some(directory) = env::var_os("LUST_GEOMETRY_SURVEY_DIR") {
                let file = PathBuf::from(directory).join(format!("missing-{name}.tsv"));
                fs::write(&file, listing(survey)).expect("write survey listing");
            }
        }
        assert_eq!((compact.planned, compact.complete_groups), (14_061, 1_967));
        assert_eq!((balanced.planned, balanced.complete_groups), (12_407, 855));
        // 到达站位与方向档无关。两档下都只剩一条 0.103 m 的短车道没有接点，
        // 它两端的两个路口各有一条机动。
        assert_eq!(attachment_rejections(compact), (2, 2));
        assert_eq!(attachment_rejections(balanced), (2, 2));
    }
}
