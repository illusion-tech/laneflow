//! 逐来源组核查。
//!
//! 整网转换在第一处拒绝停止，只能给出一个原因。这里把来源网络按来源组逐一裁出，
//! 各自走一遍正式的转换流程，给出每个来源组的结果和拒绝类别。
//!
//! 结果只用于核查。裁剪后的网络缺少外围路口，跨来源组的车道对不参加核对，
//! 所以转换成功的来源组数是整网结果的上界。

use std::{
    collections::{BTreeMap, HashSet},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use laneflow_static_network::SpatialBuildOption;
use serde::Serialize;

use crate::{
    DirectionProfile, RejectionCode, Result, SourceShapeRecovery,
    config::Delivery,
    convert::{
        arrival::Arrivals,
        inputs::VerifiedInputs,
        population::select_population,
        routes::{compiled::checked_revision_with_spatial, validate_population_route_edges},
        topology::{
            SourceGroup, TopologyConvertOptions, convert_network_packages, regeneration_groups,
        },
    },
    output::{emit::junction_regeneration::SourceControls, geom::ReportSource},
    source::recheck_source_revision,
    sumo::{SUMO_ID_PREFIX, SumoNetwork, SumoTlLogic},
    verify_source,
};

/// 核查哪一种路口几何。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum JunctionGeometry {
    /// 全网路口重新生成，即可执行转换的流程。
    #[default]
    Regenerated,
    /// 沿用来源的路口内部车道，不重新生成。
    Source,
}

impl std::str::FromStr for JunctionGeometry {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        match value {
            "regenerated" => Ok(Self::Regenerated),
            "source" => Ok(Self::Source),
            other => Err(format!("expected regenerated or source, got {other:?}")),
        }
    }
}

/// 逐来源组核查的选项。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GroupAssessmentOptions {
    pub direction_profile: DirectionProfile,
    pub source_shape_recovery: SourceShapeRecovery,
    pub junction_geometry: JunctionGeometry,
    /// 跳过来源控制检查，查看几何、交会与读回的结果。跳过后各组的制品不绑定让行，
    /// 只用于核查。只对重新生成的路口几何有意义。
    pub skip_source_controls: bool,
}

/// 全部来源组的核查结果，按来源组的确定顺序排列。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupAssessment {
    format_version: &'static str,
    direction_profile: DirectionProfile,
    junction_geometry: JunctionGeometry,
    source_controls: &'static str,
    summary: Summary,
    groups: Vec<GroupOutcome>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    groups: usize,
    maneuvers: usize,
    converted_groups: usize,
    converted_maneuvers: usize,
    /// 各拒绝类别下的来源组数和机动数。每个来源组只计第一处拒绝。
    rejected: BTreeMap<&'static str, Tally>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
struct Tally {
    groups: usize,
    maneuvers: usize,
}

/// 一个来源组的结果。
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupOutcome {
    index: usize,
    junctions: Vec<String>,
    maneuvers: usize,
    #[serde(flatten)]
    result: GroupResult,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
enum GroupResult {
    #[serde(rename_all = "camelCase")]
    Converted { published_maneuvers: u64 },
    Rejected {
        code: RejectionCode,
        subjects: Vec<String>,
        message: String,
    },
}

impl GroupAssessment {
    /// 来源组总数。
    #[must_use]
    pub fn groups(&self) -> usize {
        self.summary.groups
    }

    /// 转换成功并通过读回的来源组数。
    #[must_use]
    pub fn converted_groups(&self) -> usize {
        self.summary.converted_groups
    }

    /// 某一拒绝类别下的来源组数。
    #[must_use]
    pub fn rejected_groups(&self, code: RejectionCode) -> usize {
        self.summary
            .rejected
            .get(code.stable_name())
            .map_or(0, |tally| tally.groups)
    }
}

/// 核验固定 LuST 输入，逐来源组走转换流程并出具结果。
///
/// # Errors
///
/// 来源、人口或到达站位不可用，或来源组无法划分时返回错误。单个来源组的拒绝
/// 保留在结果中，不作为错误返回。
pub fn assess_groups(
    source_dir: &Path,
    options: GroupAssessmentOptions,
) -> Result<GroupAssessment> {
    let verified = verify_source(source_dir)?;
    let input = VerifiedInputs::read(
        &verified,
        Delivery::Executable,
        options.direction_profile,
        options.source_shape_recovery,
    )?;
    recheck_source_revision(verified.source_dir())?;
    let population =
        select_population(&input.vehicles, input.options.require_lust_population_count)?;
    validate_population_route_edges(&input.network, &population)?;
    let arrivals = Arrivals::from_population(&input.network, &population)?;
    assess_network(
        &Source {
            network: &input.network,
            signals: &input.signals,
            profiles: input.profiles.rows(),
            arrivals: &arrivals,
            report_source: &input.source,
        },
        &input.options,
        options,
    )
}

pub(crate) struct Source<'a> {
    pub network: &'a SumoNetwork,
    pub signals: &'a [SumoTlLogic],
    pub profiles: &'a [crate::output::model::VehicleProfile],
    pub arrivals: &'a Arrivals,
    pub report_source: &'a ReportSource,
}

pub(crate) fn assess_network(
    source: &Source<'_>,
    conversion: &TopologyConvertOptions,
    options: GroupAssessmentOptions,
) -> Result<GroupAssessment> {
    let mut conversion = conversion.clone();
    conversion.emit_infeasibility_report = false;
    conversion.regenerate_junction_geometry =
        options.junction_geometry == JunctionGeometry::Regenerated;
    conversion.source_controls = if options.skip_source_controls {
        SourceControls::SkippedForAssessment
    } else {
        SourceControls::Enforced
    };
    let groups = regeneration_groups(
        source.network,
        source.signals,
        &conversion,
        source.report_source,
        source.arrivals,
    )?;

    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(groups.len().max(1));
    // 每个来源组独立转换，结果按来源组序号归位，与线程数和完成顺序无关。
    let mut rows: Vec<GroupOutcome> = std::thread::scope(|threads| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                threads.spawn(|| {
                    let mut rows = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(group) = groups.get(index) else {
                            break;
                        };
                        rows.push(GroupOutcome {
                            index,
                            junctions: group.junctions.iter().cloned().collect(),
                            maneuvers: group.maneuvers,
                            result: assess_group(source, &conversion, group),
                        });
                    }
                    rows
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("assessment worker"))
            .collect()
    });
    rows.sort_by_key(|outcome| outcome.index);

    let mut summary = Summary {
        groups: rows.len(),
        ..Summary::default()
    };
    for outcome in &rows {
        summary.maneuvers += outcome.maneuvers;
        match &outcome.result {
            GroupResult::Converted { .. } => {
                summary.converted_groups += 1;
                summary.converted_maneuvers += outcome.maneuvers;
            }
            GroupResult::Rejected { code, .. } => {
                let tally = summary.rejected.entry(code.stable_name()).or_default();
                tally.groups += 1;
                tally.maneuvers += outcome.maneuvers;
            }
        }
    }
    Ok(GroupAssessment {
        format_version: "0.1",
        direction_profile: options.direction_profile,
        junction_geometry: options.junction_geometry,
        source_controls: match (options.junction_geometry, conversion.source_controls) {
            (JunctionGeometry::Source, _) => "notApplicable",
            (_, SourceControls::Enforced) => "enforced",
            (_, SourceControls::SkippedForAssessment) => "skipped",
        },
        summary,
        groups: rows,
    })
}

fn assess_group(
    source: &Source<'_>,
    conversion: &TopologyConvertOptions,
    group: &SourceGroup,
) -> GroupResult {
    let mut network = source.network.clone();
    let junctions: Vec<&str> = group
        .junctions
        .iter()
        .map(|id| id.strip_prefix(SUMO_ID_PREFIX).unwrap_or(id))
        .collect();
    network.retain_junction_owners(&junctions);
    let controllers: HashSet<String> = network
        .connections
        .iter()
        .filter_map(|link| link.tl_id.clone())
        .collect();
    network
        .tl_logics
        .retain(|logic| controllers.contains(&logic.id));
    let programs: Vec<SumoTlLogic> = source
        .signals
        .iter()
        .filter(|logic| controllers.contains(&logic.id))
        .cloned()
        .collect();
    let roads: HashSet<&str> = network.edges.iter().map(|edge| edge.id.as_str()).collect();
    let arrivals = source.arrivals.on_roads(|road| roads.contains(road));

    // 转换里的断言失败也只记在这个来源组上，其余来源组照常核查。
    let converted = catch_unwind(AssertUnwindSafe(|| {
        let (artifacts, _, _) = convert_network_packages(
            &network,
            &programs,
            source.profiles,
            conversion,
            source.report_source.clone(),
            &arrivals,
        )?;
        checked_revision_with_spatial(
            &artifacts.network_lfca,
            SpatialBuildOption::RetainAvailable,
        )?;
        Ok::<_, crate::Error>(artifacts.counts.maneuver_paths)
    }));
    match converted {
        Ok(Ok(published_maneuvers)) => GroupResult::Converted {
            published_maneuvers,
        },
        Ok(Err(error)) => {
            let (code, subjects) = error.rejection();
            GroupResult::Rejected {
                code,
                subjects: subjects.to_vec(),
                message: error.to_string(),
            }
        }
        Err(panic) => GroupResult::Rejected {
            code: RejectionCode::Unclassified,
            subjects: Vec::new(),
            message: format!(
                "conversion panicked: {}",
                panic
                    .downcast_ref::<String>()
                    .map(String::as_str)
                    .or_else(|| panic.downcast_ref::<&str>().copied())
                    .unwrap_or("no message")
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use laneflow_compiler::RigidTwoAxleGeometryInput;

    use super::*;
    use crate::convert::profiles::VehicleProfiles;

    /// 两个互不相连的路口：`J` 只有一条直行；`K` 有两条相交的直行，其中一条让行。
    const NETWORK: &str = r#"<net>
          <location netOffset="0,0" convBoundary="-100,-100,300,100"/>
          <edge id="W" from="w" to="J"><lane id="W_0" index="0" length="28" speed="5" shape="-40,0 -12,0"/></edge>
          <edge id="E" from="J" to="e"><lane id="E_0" index="0" length="28" speed="5" shape="12,0 40,0"/></edge>
          <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" length="24" speed="5" shape="-12,0 12,0"/></edge>
          <edge id="KW" from="kw" to="K"><lane id="KW_0" index="0" length="28" speed="5" shape="160,0 188,0"/></edge>
          <edge id="KE" from="K" to="ke"><lane id="KE_0" index="0" length="28" speed="5" shape="212,0 240,0"/></edge>
          <edge id="KN" from="kn" to="K"><lane id="KN_0" index="0" length="28" speed="5" shape="200,40 200,12"/></edge>
          <edge id="KS" from="K" to="ks"><lane id="KS_0" index="0" length="28" speed="5" shape="200,-12 200,-40"/></edge>
          <edge id=":K_0" function="internal"><lane id=":K_0_0" index="0" length="24" speed="5" shape="188,0 212,0"/></edge>
          <edge id=":K_1" function="internal"><lane id=":K_1_0" index="0" length="24" speed="5" shape="200,12 200,-12"/></edge>
          <junction id="w" type="dead_end" intLanes=""/>
          <junction id="e" type="dead_end" intLanes=""/>
          <junction id="kw" type="dead_end" intLanes=""/>
          <junction id="ke" type="dead_end" intLanes=""/>
          <junction id="kn" type="dead_end" intLanes=""/>
          <junction id="ks" type="dead_end" intLanes=""/>
          <junction id="J" type="priority" intLanes=":J_0_0" shape="-13,-6 13,-6 13,6 -13,6">
            <request index="0" response="0" foes="0" cont="0"/>
          </junction>
          <junction id="K" type="priority" intLanes=":K_0_0 :K_1_0" shape="187,-13 213,-13 213,13 187,13">
            <request index="0" response="10" foes="10" cont="0"/>
            <request index="1" response="00" foes="01" cont="0"/>
          </junction>
          <connection from="W" to="E" fromLane="0" toLane="0" via=":J_0_0"/>
          <connection from=":J_0" to="E" fromLane="0" toLane="0"/>
          <connection from="KW" to="KE" fromLane="0" toLane="0" via=":K_0_0"/>
          <connection from=":K_0" to="KE" fromLane="0" toLane="0"/>
          <connection from="KN" to="KS" fromLane="0" toLane="0" via=":K_1_0"/>
          <connection from=":K_1" to="KS" fromLane="0" toLane="0"/>
        </net>"#;

    fn assess(skip_source_controls: bool) -> GroupAssessment {
        assess_with(GroupAssessmentOptions {
            skip_source_controls,
            ..GroupAssessmentOptions::default()
        })
    }

    fn assess_with(options: GroupAssessmentOptions) -> GroupAssessment {
        let network = crate::sumo::parse_sumo_network_xml(NETWORK).expect("network");
        let mut profiles =
            VehicleProfiles::explicit_xml(include_str!("../tests/fixtures/minimal/vtypes.add.xml"))
                .expect("profiles")
                .rows()[..1]
                .to_vec();
        profiles[0].geometry = Some(
            RigidTwoAxleGeometryInput {
                wheelbase_m: 2.8,
                track_width_m: 1.6,
                reference_height_m: 0.5,
                rear_overhang_m: 1.1,
                width_m: 1.8,
                bottom_height_m: -0.3,
                top_height_m: 1.0,
                max_steering_angle_rad: 0.54,
                max_steering_rate_rad_s: 0.55,
            }
            .into(),
        );
        let report_source = ReportSource::unverified_unknown();
        assess_network(
            &Source {
                network: &network,
                signals: &[],
                profiles: &profiles,
                arrivals: &Arrivals::default(),
                report_source: &report_source,
            },
            &TopologyConvertOptions::default(),
            options,
        )
        .expect("assessment")
    }

    #[test]
    fn each_source_group_gets_its_own_outcome_and_rejection_category() {
        let enforced = assess(false);
        assert_eq!(enforced.groups(), 2);
        assert_eq!(enforced.converted_groups(), 1);
        assert_eq!(
            enforced.rejected_groups(RejectionCode::SourceYieldWithoutPlan),
            1
        );

        let report = serde_json::to_value(&enforced).expect("report");
        assert_eq!(report["sourceControls"], "enforced");
        assert_eq!(report["summary"]["maneuvers"], 3);
        assert_eq!(report["summary"]["convertedManeuvers"], 1);
        let [straight, crossing] = report["groups"].as_array().expect("groups").as_slice() else {
            panic!("two source groups");
        };
        assert_eq!(straight["junctions"], serde_json::json!(["sumo:J"]));
        assert_eq!(straight["status"], "converted");
        assert_eq!(straight["publishedManeuvers"], 1);
        assert_eq!(crossing["junctions"], serde_json::json!(["sumo:K"]));
        assert_eq!(crossing["status"], "rejected");
        assert_eq!(crossing["code"], "LF-LUST-SOURCE-YIELD-WITHOUT-PLAN");
        assert_eq!(crossing["subjects"].as_array().expect("subjects").len(), 1);
        assert!(
            crossing["message"]
                .as_str()
                .expect("message")
                .contains("source yield obligations without a qualified network gate")
        );

        // 结果与线程调度无关。
        assert_eq!(assess(false), enforced);
    }

    #[test]
    fn skipping_source_controls_exposes_the_next_rejection_without_converting_the_group() {
        let skipped = assess(true);
        assert_eq!(skipped.groups(), 2);
        assert_eq!(skipped.converted_groups(), 1);
        // 来源控制不再拦住相交的路口，露出的是读回核对的拒绝：两条连接的接触范围超出来源。
        assert_eq!(
            skipped.rejected_groups(RejectionCode::SourceYieldWithoutPlan),
            0
        );
        assert_eq!(
            skipped.rejected_groups(RejectionCode::InteractionNewOverlap),
            1
        );
        let report = serde_json::to_value(&skipped).expect("report");
        assert_eq!(report["sourceControls"], "skipped");
        assert_eq!(
            report["groups"][1]["subjects"].as_array().map(Vec::len),
            Some(2)
        );
    }

    /// 固定来源上的逐来源组基线。数字只应随转换器的改进增加。
    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at the fixed LuST source"]
    fn fixed_lust_group_assessment() {
        let source = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let assess = |skip_source_controls| {
            assess_groups(
                &source,
                GroupAssessmentOptions {
                    direction_profile: DirectionProfile::Compact5Deg,
                    skip_source_controls,
                    ..GroupAssessmentOptions::default()
                },
            )
            .expect("fixed LuST assessment")
        };
        let enforced = assess(false);
        assert_eq!(
            (enforced.summary.groups, enforced.summary.maneuvers),
            (1_992, 14_098)
        );
        assert_eq!(
            (
                enforced.summary.converted_groups,
                enforced.summary.converted_maneuvers
            ),
            (41, 137)
        );
        assert_eq!(enforced.rejected_groups(RejectionCode::Unclassified), 0);
        let controls = [
            (RejectionCode::SourceContinuation, 1_301),
            (RejectionCode::SourceYieldWithoutPlan, 261),
            (RejectionCode::SourcePermissiveGreen, 181),
            (RejectionCode::SourceRequestAsymmetric, 52),
            (RejectionCode::SourceYieldAtSignal, 14),
        ];
        for (code, groups) in controls {
            assert_eq!(enforced.rejected_groups(code), groups, "{code:?}");
        }

        let skipped = assess(true);
        assert_eq!(
            (
                skipped.summary.converted_groups,
                skipped.summary.converted_maneuvers
            ),
            (47, 151)
        );
        let geometry = [
            (RejectionCode::InteractionCreatedContact, 781),
            (RejectionCode::InteractionUnproven, 592),
            (RejectionCode::InteractionNewOverlap, 265),
            (RejectionCode::LaneNotEmittable, 176),
            (RejectionCode::InteractionChangedMeetings, 74),
            (RejectionCode::ConnectionMissing, 25),
            (RejectionCode::Validation, 19),
            (RejectionCode::InteractionUnprovenCrossing, 12),
            (RejectionCode::Unclassified, 1),
        ];
        for (code, groups) in geometry {
            assert_eq!(skipped.rejected_groups(code), groups, "{code:?}");
        }
        for code in controls.map(|(code, _)| code) {
            assert_eq!(skipped.rejected_groups(code), 0, "{code:?}");
        }
    }
}
