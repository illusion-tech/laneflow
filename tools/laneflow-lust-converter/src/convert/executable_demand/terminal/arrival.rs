use super::{JUNCTION, SIGNALS};
use crate::{
    Result,
    convert::{
        arrival::{arrival_key, station_mm},
        executable_demand::{DUE, convert_with_signals, install_world},
        routes::compiled::{checked_revision, edge_ordinal},
    },
    output::emit::{LUST_NAMESPACE, observe, registration_fixture},
};
use laneflow_compiler::{CompileProfile, derive_canonical_stable_id_v1, road_editing as re};
use laneflow_runtime::{
    PolicyPin, RouteError, RouteRegisterInput, TickInput, VehicleSpawnInput, VehicleStatus,
    WorldPolicySelection,
};
use laneflow_static_contract::{EntityKind, VehicleProfileId};

const WEST: &str = "west_0";
const STEP_MS: u64 = 8;

fn cut_west(
    model: &re::RoadEditingSourceModule,
    cuts_mm: [u32; 3],
) -> Result<re::RoadEditingSourceModule> {
    let limits = CompileProfile::single_network_1m_stable_entities();
    let mut builder = re::RoadEditingSourceModuleBuilder::new(
        model.header().clone(),
        model.geometry_accuracy_profile(),
        model.geometry_direction_profile(),
        &limits,
    )?;
    for alignment in model.road_alignments() {
        builder.add_alignment(alignment.clone())?;
    }
    // 776573745f30 是原文 west_0 的 UTF-8 十六进制。链尾保留原路口边引用。
    let keys = cuts_mm.map(|p| format!("arrival.776573745f30.{p}"));
    let chain = || keys.iter().map(String::as_str).chain([WEST]);
    for row in model.declarations() {
        let edited = match row {
            re::RoadEditingDeclaration::AuthoringLane(lane)
                if lane.edge_chain()[0].local_key() == WEST =>
            {
                re::RoadEditingDeclaration::AuthoringLane(
                    lane.clone().with_edge_chain(
                        chain()
                            .map(re::LaneEdgeReference::local)
                            .collect::<std::result::Result<_, _>>()?,
                        cuts_mm.map(|p| f64::from(p) / 1_000.0).to_vec(),
                    )?,
                )
            }
            re::RoadEditingDeclaration::LaneEdge(original) if original.lane_edge_key() == WEST => {
                for (key, next) in chain().zip(chain().skip(1)) {
                    builder.add_declaration(re::RoadEditingDeclaration::LaneEdge(
                        re::LaneEdgeInput::try_new(
                            key,
                            original.speed_limit_meters_per_second(),
                            vec![re::LaneEdgeReference::local(next)?],
                            None,
                        )?,
                    ))?;
                }
                row.clone()
            }
            _ => row.clone(),
        };
        builder.add_declaration(edited)?;
    }
    for region in model.conflict_zone_regions() {
        builder.add_conflict_zone_region(region.clone())?;
    }
    Ok(builder.finish()?)
}

#[test]
fn interior_destinations_and_through_traffic_share_the_controlled_lane() {
    let (converted, source) = observe::capture_edited_source(
        |model| {
            let cuts = ["车辆-1", "veh_000001", "1"]
                .map(|id| station_mm(arrival_key(id), 20_000).expect("20 m admits arrival cells"));
            cut_west(model, cuts)
        },
        || convert_with_signals(JUNCTION, SIGNALS, &DUE.replace("A B C", "west south")),
    );
    converted.expect("original controlled junction with its split approach compiles");
    let (lfca, policy) = registration_fixture::with_signal_policy(&source).expect("host policy");
    let revision = checked_revision(&lfca).expect("checked LFCA with all terminal edges");
    let edges = [
        "arrival.776573745f30.2323",
        "arrival.776573745f30.7777",
        "arrival.776573745f30.15050",
        WEST,
        ":J_1_0",
        "south_0",
    ]
    .map(|id| edge_ordinal(&revision, &format!("sumo:{id}")).expect("fixture lane"));
    let relations = revision.traffic().relations();
    assert!(
        edges[..3]
            .iter()
            .all(|e| relations.stop_line_for_edge(*e).is_none()),
        "interior cuts"
    );
    assert!(
        relations.stop_line_for_edge(edges[3]).is_some(),
        "original stop line"
    );
    let stable =
        derive_canonical_stable_id_v1(EntityKind::VehicleProfile, LUST_NAMESPACE, "passenger1")
            .expect("passenger profile key");
    let profile = revision
        .identity()
        .ordinal(VehicleProfileId::from_untyped(stable))
        .expect("passenger profile");
    // 最后一例在原车道 6 m 处摆放 5 m 车身，前杠在第 2 段，车尾仍在第 1 段。
    for (count, last_progress, start_index, start_progress) in [
        (1, 2_323, 0, 0),
        (2, 7_777 - 2_323, 0, 0),
        (3, 15_050 - 7_777, 0, 0),
        (6, 20_000, 0, 0),
        (6, 20_000, 1, 6_000 - 2_323),
    ] {
        let mut world = install_world(
            &revision,
            WorldPolicySelection::Pinned(PolicyPin { policy }),
            STEP_MS,
        );
        assert_eq!(
            world.register_route(RouteRegisterInput::new(edges[..4].to_vec())),
            Err(RouteError::ManeuverMismatch),
            "the unsatisfied stop line still rejects a terminal route"
        );
        let route = world
            .register_route(RouteRegisterInput::new(edges[..count].to_vec()))
            .expect("registered full route");
        let spawn = VehicleSpawnInput::new(profile, route, start_index, start_progress, 0);
        let spawn = if start_index == 0 {
            spawn.with_open_entrance()
        } else {
            spawn
        };
        let vehicle = world
            .spawn_vehicle(spawn)
            .expect("place vehicle on original west lane");
        let mut last_red_stop = None;
        let mut passed_internal = false;
        // 南向在原程序前 35 s 为红，随后 31 s 为绿。
        for _ in 0..8_250 {
            world.step(TickInput::new(STEP_MS)).expect("regular tick");
            let state = world.vehicle(vehicle).expect("committed vehicle");
            if count == edges.len() && world.tick_index() * STEP_MS < 35_000 {
                assert!(
                    state.route_edge_index() <= 3,
                    "crossed south on red at tick {}",
                    world.tick_index()
                );
                if state.route_edge_index() == 3 && state.speed_mm_s() == 0 {
                    last_red_stop = Some((world.tick_index(), state.progress_mm()));
                }
            }
            passed_internal |= state.route_edge_index() == 4;
            if state.status() == VehicleStatus::Completed {
                break;
            }
        }
        let end = world.vehicle(vehicle).expect("final vehicle");
        assert_eq!(
            end.status(),
            VehicleStatus::Completed,
            "{count} route edges"
        );
        assert_eq!(
            end.route_edge_index(),
            u32::try_from(count - 1).expect("fixture cursor"),
            "completion cursor"
        );
        assert_eq!(
            end.progress_mm(),
            last_progress,
            "front bumper at the edge end"
        );
        if count == edges.len() {
            assert_eq!(
                last_red_stop,
                Some((35_000 / STEP_MS - 1, 20_000 - 15_050)),
                "front bumper held at the original stop line on the last red tick"
            );
            assert!(passed_internal, "traversed the original south maneuver");
        } else {
            assert!(
                world.tick_index() * STEP_MS < 35_000,
                "interior destination during red"
            );
        }
    }
}

#[test]
fn an_unrepresentable_cut_rejects_the_fixture_delivery() {
    let (result, _) = observe::capture_edited_source(
        |model| cut_west(model, [2_323, 7_777, 7_827]),
        || convert_with_signals(JUNCTION, SIGNALS, &DUE.replace("A B C", "west south")),
    );
    let error = result.expect_err("a 50 mm intervening edge cannot be published");
    assert!(
        matches!(&error, crate::Error::Validation { message, .. }
        if message.contains("DegenerateCanonicalSegment")),
        "{error}"
    );
}
