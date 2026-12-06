//! 从同一个来源路口取得整组内连接再生成的输入。

use std::collections::{HashMap, HashSet};

use crate::{
    Error, Result,
    output::model::{ManeuverPath, Movement},
    sumo::{SUMO_ID_PREFIX, SumoLane, SumoNetwork, net::SumoJunction},
};

use super::{NormalizedTopology, RequestBindings, requests::RequestBinding};

pub(crate) struct JunctionInput<'a> {
    /// 按来源环顺序投影到与车道一致的规范坐标。
    pub contour: Vec<[f64; 3]>,
    pub approaches: Vec<&'a SumoLane>,
    pub maneuvers: Vec<ManeuverInput<'a>>,
}

pub(crate) struct ManeuverInput<'a> {
    pub movement: &'a Movement,
    pub path: &'a ManeuverPath,
    pub entry: &'a SumoLane,
    pub exit: &'a SumoLane,
    pub request: Option<&'a RequestBinding>,
}

impl<'a> JunctionInput<'a> {
    /// 缺少来源轮廓时返回 `None`，保留轮廓与请求旁证各自的缺失状态。
    pub(crate) fn from_source(
        network: &'a SumoNetwork,
        topology: &'a NormalizedTopology,
        requests: &'a RequestBindings,
        junction: &SumoJunction,
    ) -> Result<Option<Self>> {
        let Some(shape) = junction.shape()? else {
            return Ok(None);
        };
        let origin = network.location.canonical_origin()?;
        let contour = shape
            .into_iter()
            .map(|point| network.location.canonical_point(origin, point))
            .collect::<Result<_>>()?;

        let roads: HashSet<_> = network
            .edges
            .iter()
            .filter(|edge| {
                !edge.function_internal
                    && (edge.from_junction_id.as_deref() == Some(junction.id.as_str())
                        || edge.to_junction_id.as_deref() == Some(junction.id.as_str()))
            })
            .map(|edge| edge.id.as_str())
            .collect();
        let approaches: Vec<_> = network
            .lanes
            .iter()
            .filter(|lane| roads.contains(lane.edge_id.as_str()))
            .collect();
        let lanes_by_id: HashMap<_, _> = approaches
            .iter()
            .map(|&lane| (lane.id.as_str(), lane))
            .collect();
        let junction_id = format!("{SUMO_ID_PREFIX}{}", junction.id);
        let movements: HashMap<_, _> = topology
            .movements
            .iter()
            .filter(|movement| movement.junction_id == junction_id)
            .map(|movement| (movement.id.as_str(), movement))
            .collect();
        let approach = |id: &str| {
            id.strip_prefix(SUMO_ID_PREFIX)
                .and_then(|id| lanes_by_id.get(id).copied())
                .ok_or_else(|| {
                    Error::SumoModel(format!(
                        "junction {:?} maneuver references an unknown approach lane {id:?}",
                        junction.id
                    ))
                })
        };
        let maneuvers = topology
            .maneuver_paths
            .iter()
            .filter_map(|path| {
                movements
                    .get(path.movement_id.as_str())
                    .map(|&movement| (path, movement))
            })
            .map(|(path, movement)| {
                Ok(ManeuverInput {
                    movement,
                    path,
                    entry: approach(&path.entry_edge_id)?,
                    exit: approach(&path.exit_edge_id)?,
                    request: requests.binding(&path.id),
                })
            })
            .collect::<Result<_>>()?;

        Ok(Some(Self {
            contour,
            approaches,
            maneuvers,
        }))
    }
}

mod tests {
    use super::*;
    use crate::{
        config::Delivery,
        convert::{
            junction::{StubWeldGate, normalize_junctions},
            profiles::VehicleProfiles,
        },
        output::{
            emit::SUMO_LANE_WIDTH_METERS,
            geom::{
                junction_curve::{Anchor, synthesize},
                junction_sweep::certify_sweep,
            },
            model::VehicleProfile,
        },
        source::verify::prepare_verified_lust_inputs,
        sumo::parse_sumo_network_xml,
    };
    use laneflow_compiler::GeometryDirectionProfile;

    #[test]
    #[ignore = "requires LUST_SOURCE_DIR at c4bd5bd3"]
    fn lust_158_has_one_input_for_all_eight_source_maneuvers() {
        let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
        let source = prepare_verified_lust_inputs(&root).expect("verified LuST source");
        let network = parse_sumo_network_xml(source.net_xml()).expect("source network");
        let topology = normalize_junctions(
            &network,
            &StubWeldGate::VerifiedDomain {
                net_digest: source.report_source().net_digest().map(str::to_owned),
            },
        )
        .expect("normalize the source topology");
        let requests = RequestBindings::new(&network, &topology);
        let junction = network.junction("-158").expect("source junction");
        let input = JunctionInput::from_source(&network, &topology, &requests, junction)
            .expect("regeneration input")
            .expect("source contour");

        assert_eq!(input.contour.len(), 6);
        assert_eq!(input.contour[0], [-435.39, 0.0, 1_291.36]);
        assert_eq!(input.contour[5], [-435.61, 0.0, 1_275.0]);
        assert_eq!(input.approaches.len(), 14);
        assert_eq!(input.maneuvers.len(), 8);
        assert!(input.maneuvers.iter().all(|maneuver| {
            maneuver.request.is_some() && maneuver.movement.junction_id == "sumo:-158"
        }));

        let turn_id =
            &topology.path_by_connection[&("-30892#2".to_owned(), 2, "-30298".to_owned(), 1)];
        let turn = input
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.path.id == *turn_id)
            .expect("source left turn");
        assert_eq!(
            turn.path.internal_edge_ids,
            ["sumo::-158_3_0", "sumo::-158_8_0"]
        );
        assert_eq!(turn.entry.id, "-30892#2_2");
        assert_eq!(turn.exit.id, "-30298_1");
        let request = turn.request.expect("terminal request binding");
        assert_eq!(request.index, 3);
        assert_eq!(request.internal_lane_id, "sumo::-158_8_0");
        assert_eq!(request.response, "11100000");
        assert_eq!(request.cont, Some(true));
        let through = input
            .maneuvers
            .iter()
            .find(|maneuver| maneuver.entry.id == turn.entry.id && maneuver.exit.id == "-30892#3_2")
            .expect("shared-entry through maneuver");
        assert_eq!(requests.foes(&turn.path.id, &through.path.id), Some(false));
        let opposite: Vec<_> = input
            .maneuvers
            .iter()
            .filter(|maneuver| maneuver.movement.from_road_edge_id == "--30892#3")
            .filter(|maneuver| maneuver.movement.to_road_edge_id == "--30892#2")
            .collect();
        assert_eq!(opposite.len(), 3);
        assert!(
            opposite
                .iter()
                .all(|maneuver| { requests.foes(&turn.path.id, &maneuver.path.id) == Some(true) })
        );

        let obligations = requests.source_yield(&turn.path.id).expect("source yield");
        assert_eq!(obligations.cont, Some(true));
        let expected: HashSet<_> = opposite
            .iter()
            .map(|maneuver| maneuver.path.id.as_str())
            .collect();
        assert_eq!(
            obligations.yield_to.into_iter().collect::<HashSet<_>>(),
            expected
        );

        let profiles = VehicleProfiles::read_verified(source.source(), Delivery::Executable)
            .expect("vehicle geometry");
        let passenger = profiles
            .rows()
            .iter()
            .find(|p| p.id == "sumo:passenger1")
            .expect("passenger1");
        prove_left_turn(&network, &input, turn, passenger);
    }

    fn prove_left_turn(
        network: &SumoNetwork,
        input: &JunctionInput<'_>,
        turn: &ManeuverInput<'_>,
        profile: &VehicleProfile,
    ) {
        let origin = network
            .location
            .canonical_origin()
            .expect("canonical origin");
        let points = |lane: &SumoLane| {
            lane.shape
                .iter()
                .map(|&point| {
                    network
                        .location
                        .canonical_point(origin, point)
                        .expect("canonical lane")
                })
                .collect::<Vec<_>>()
        };
        let entry = points(turn.entry);
        let exit = points(turn.exit);
        let start = anchor(entry[entry.len() - 2], entry[entry.len() - 1], 0.5);
        let finish = anchor(exit[1], exit[2], 0.625);
        let width = |lane: &SumoLane| {
            lane.width.map_or(SUMO_LANE_WIDTH_METERS, |width| {
                width.to_f64().expect("lane width")
            })
        };
        let surface = [
            input.contour.iter().map(|&[x, _, z]| [x, z]).collect(),
            lane_strip(&entry, width(turn.entry), true),
            lane_strip(&exit, width(turn.exit), false),
        ];
        let vehicle_length_mm = (profile.length * 1_000.0).round() as u32;
        assert_eq!(vehicle_length_mm, 5_000);
        let body = profile
            .geometry
            .expect("passenger body")
            .canonical(vehicle_length_mm)
            .expect("canonical passenger body");
        let mut last_rejection = None;
        let result = synthesize(
            start,
            finish,
            GeometryDirectionProfile::Balanced2Deg,
            |curve, _| {
                let mut work = 1_000_000;
                let proof = certify_sweep(
                    curve.controls(),
                    &surface,
                    body,
                    vehicle_length_mm,
                    1.2,
                    &mut work,
                );
                last_rejection = proof.err();
                proof.is_ok()
            },
        );
        let (curve, chords) = result.unwrap_or_else(|| panic!(
            "nominal -158 left turn: no certified bounded candidate (last rejection: {last_rejection:?})"
        ));
        assert_eq!(curve.at(0.0), start.point);
        assert_eq!(curve.at(1.0), finish.point);
        assert!(chords.len() > 2);
    }

    fn anchor(start: [f64; 3], end: [f64; 3], fraction: f64) -> Anchor {
        let tangent = std::array::from_fn(|i| end[i] - start[i]);
        Anchor {
            point: std::array::from_fn(|i| start[i] + tangent[i] * fraction),
            tangent,
            curvature: [0.0; 3],
        }
    }

    // 名义车道条带的 30 mm 接缝重叠只沿切向，覆盖来源边界的厘米级拼接误差。
    fn lane_strip(points: &[[f64; 3]], width: f64, entry: bool) -> Vec<[f64; 2]> {
        let mut spine: Vec<_> = points.iter().map(|&[x, _, z]| [x, z]).collect();
        let directions: Vec<_> = spine
            .windows(2)
            .map(|pair| {
                let [x, z] = [pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]];
                let length = x.hypot(z);
                assert!(length > 0.0, "nondegenerate approach chord");
                [x / length, z / length]
            })
            .collect();
        let last = spine.len() - 1;
        let (join, [x, z], scale) = if entry {
            (last, directions[last - 1], 0.03)
        } else {
            (0, directions[0], -0.03)
        };
        spine[join][0] += x * scale;
        spine[join][1] += z * scale;

        let mut left = Vec::with_capacity(spine.len());
        let mut right = Vec::with_capacity(spine.len());
        for (i, [x, z]) in spine.into_iter().enumerate() {
            let [in_x, in_z] = directions[i.saturating_sub(1)];
            let [out_x, out_z] = directions[i.min(directions.len() - 1)];
            let miter = width * 0.5 / (1.0 + in_x * out_x + in_z * out_z);
            let [dx, dz] = [-miter * (in_z + out_z), miter * (in_x + out_x)];
            left.push([x + dx, z + dz]);
            right.push([x - dx, z - dz]);
        }
        left.extend(right.into_iter().rev());
        left
    }
}
