//! 正式转换与逐车验收共用已核验的源字节、车型和 DUE 文件次序。
use crate::{
    Result, VerifiedSourceSet,
    config::{Delivery, DirectionProfile, SourceShapeRecovery},
    convert::{
        TopologyConvertOptions, population::is_population_candidate, profiles::VehicleProfiles,
    },
    output::{digest::sha256_digest, geom::ReportSource},
    source::read_verified,
    sumo::{
        DueVehicle, SumoNetwork, SumoTlLogic, parse_due_routes_xml_filtered,
        parse_sumo_network_xml, parse_tll_static_xml,
    },
};

pub(crate) struct VerifiedInputs {
    pub network: SumoNetwork,
    pub signals: Vec<SumoTlLogic>,
    pub profiles: VehicleProfiles,
    pub vehicles: Vec<DueVehicle>,
    pub options: TopologyConvertOptions,
    pub source: ReportSource,
}

impl VerifiedInputs {
    pub fn read(
        verified: &VerifiedSourceSet,
        delivery: Delivery,
        direction_profile: DirectionProfile,
        source_shape_recovery: SourceShapeRecovery,
    ) -> Result<Self> {
        let xml = read_verified(verified, "scenario/lust.net.xml")?;
        let source = ReportSource::verified(sha256_digest(xml.as_bytes()));
        let network = parse_sumo_network_xml(&xml)?;
        drop(xml);
        let signals = parse_tll_static_xml(&read_verified(verified, "scenario/tll.static.xml")?)?;
        let profiles = VehicleProfiles::read_verified(verified, delivery)?;
        let mut vehicles = Vec::new();
        for ordinal in 0..3 {
            let path = format!("scenario/DUERoutes/local.static.{ordinal}.rou.xml");
            vehicles.extend(parse_due_file(&read_verified(verified, &path)?, ordinal)?);
        }
        let options = TopologyConvertOptions {
            direction_profile: direction_profile.compiler_profile(),
            source_shape_recovery,
            require_lust_location_anchors: true,
            require_lust_population_count: true,
            emit_infeasibility_report: delivery == Delivery::Diagnostic,
            ..TopologyConvertOptions::default()
        };
        Ok(Self {
            network,
            signals,
            profiles,
            vehicles,
            options,
            source,
        })
    }
}

pub(crate) fn parse_due_file(xml: &str, ordinal: u8) -> Result<Vec<DueVehicle>> {
    parse_due_routes_xml_filtered(xml, ordinal, is_population_candidate)
}
