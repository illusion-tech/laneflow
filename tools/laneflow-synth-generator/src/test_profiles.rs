//! 测试夹具的显式世界输入。仅通过开发依赖的 profile-fixtures 特性启用。
use laneflow_compiler::{IidmVehicleProfileInput, ParticipantClassReference, VehicleProfileInput};
use laneflow_format::FormatLimits;
use laneflow_static_network::{CheckedParticipantProfileSet, SharedNetworkRevision};
use std::sync::Arc;
pub type Profiles = Arc<CheckedParticipantProfileSet>;
pub fn read(bytes: &[u8]) -> Profiles {
    Arc::new(CheckedParticipantProfileSet::read(bytes, FormatLimits::HARD).expect("fixture LFPS"))
}
pub fn compile(namespace: &str, rows: &[VehicleProfileInput<'_>]) -> Profiles {
    let data =
        laneflow_compiler::profile_set::compile_profile_set(namespace, rows, FormatLimits::HARD)
            .expect("compile fixture LFPS");
    read(data.bytes())
}
pub fn empty() -> Profiles {
    compile("fixture/empty", &[])
}
pub fn iidm() -> IidmVehicleProfileInput {
    IidmVehicleProfileInput {
        length_meters: 4.5,
        desired_speed_meters_per_second: 13.75,
        min_gap_meters: 2.0,
        time_headway_seconds: 1.4,
        max_acceleration_meters_per_second_squared: 1.8,
        comfortable_deceleration_meters_per_second_squared: 2.0,
        emergency_deceleration_meters_per_second_squared: 4.5,
    }
}
pub fn car<'a>(key: &'a str, class: &'a str) -> VehicleProfileInput<'a> {
    VehicleProfileInput {
        vehicle_profile_key: key,
        participant_class: ParticipantClassReference::local(class),
        geometry: crate::PASSENGER_CAR_GEOMETRY,
        iidm: iidm(),
    }
}
pub fn road(ns: &str) -> Profiles {
    compile(ns, &[car("car", "road-user")])
}
pub fn full() -> Profiles {
    compile(
        "city/portable-full-spatial",
        &[car("standard-car", "passenger-car")],
    )
}
pub fn corridor() -> Profiles {
    read(include_bytes!(
        "../../../examples/data/v0.2-signalized-corridor.lfps"
    ))
}
pub fn has(revision: &SharedNetworkRevision, ns: &str, class: &str) -> bool {
    use laneflow_compiler::derive_canonical_stable_id_v1;
    use laneflow_static_contract::{EntityKind, ParticipantClassId};
    let stable = derive_canonical_stable_id_v1(EntityKind::ParticipantClass, ns, class).unwrap();
    revision
        .identity()
        .ordinal(ParticipantClassId::from_untyped(stable))
        .is_some()
}
/// 同一组测试用多个冻结路网，包括不声明参与者类别的最小路网。
pub fn portable(revision: &SharedNetworkRevision) -> Profiles {
    for ns in [
        "city/portable-full-spatial",
        "city/portable-migration-oracle",
        "city/portable-migration",
    ] {
        if has(revision, ns, "passenger-car") {
            return compile(ns, &[car("standard-car", "passenger-car")]);
        }
    }
    if has(revision, "policy", "vehicle") {
        return compile("policy", &[car("car", "vehicle")]);
    }
    if has(revision, "city/occupancy-index", "road-user") {
        return road("city/occupancy-index");
    }
    if has(revision, "city/parking-cutover", "road-user") {
        return road("city/parking-cutover");
    }
    if has(revision, "city/runtime-coverage", "road-user") {
        return road("city/runtime-coverage");
    }
    if has(revision, "city/waiting-scale", "road-user") {
        return road("city/waiting-scale");
    }
    if has(revision, "city/portable-resource-probe", "shared-car") {
        return resource();
    }
    if revision
        .identity()
        .entity_count(laneflow_static_contract::EntityKind::ParticipantClass)
        == 0
    {
        return empty();
    }
    if has(revision, "laneflow/signalized-corridor", "car") {
        return corridor();
    }
    panic!(
        "测试路网缺少显式的 LFPS 配对: {:?}",
        revision.network_revision()
    )
}
pub fn resource() -> Profiles {
    configured(
        "city/portable-resource-probe",
        "shared-vehicle",
        "shared-car",
    )
}
pub fn conflict(ns: &str) -> Profiles {
    configured(ns, "car", "road-user")
}
fn configured(ns: &str, key: &str, class: &str) -> Profiles {
    let mut vehicle = car(key, class);
    vehicle.iidm = IidmVehicleProfileInput {
        length_meters: 4.5,
        desired_speed_meters_per_second: 13.0,
        min_gap_meters: 2.0,
        time_headway_seconds: 1.5,
        max_acceleration_meters_per_second_squared: 1.5,
        comfortable_deceleration_meters_per_second_squared: 2.0,
        emergency_deceleration_meters_per_second_squared: 4.0,
    };
    compile(ns, &[vehicle])
}
