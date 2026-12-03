use crate::convert::{
    arrival::{arrival_key, station_mm},
    profiles::VehicleProfiles,
    topology::{TopologyConvertOptions, convert_static_from_inputs},
};
use crate::output::geom::ReportSource;

#[test]
fn independent_cut_repairs_accumulate_and_joint_controller_repairs_require_a_witness() {
    // 两条独立道路各有同一方向约束，相同中点切分分别可修。加入同一控制器后，
    // 每条道路的资格都须验证另一条的受控机动，单条提案不能恢复该控制器。
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let second = (0..10000)
        .map(|i| format!("arrival-{i}"))
        .find(|id| station_mm(arrival_key(id), 27_790) == Some(13_895))
        .unwrap();
    let run = |controlled: bool, roads: &[(&str, &str)]| {
        let mut xml = String::from(
            r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>"#,
        );
        let mut due = String::from("<routes>");
        for (i, (entry, exit)) in [("A", "C"), ("B", "E")].into_iter().enumerate() {
            let gate = if controlled {
                format!(r#"tl="J" linkIndex="{i}""#)
            } else {
                String::new()
            };
            xml.push_str(&format!(r#"
                <edge id="{entry}" from="X{i}" to="J"><lane id="{entry}_0" index="0" speed="3" length="120" shape="7983.332782155,9636.914939965 8004.526911286,9518.801397599"/></edge>
                <edge id=":J_{i}" function="internal"><lane id=":J_{i}_0" index="0" speed="3" length="5" shape="8004.526911286,9518.801397599 8005.41,9513.88"/></edge>
                <edge id="{exit}" from="J" to="Z{i}"><lane id="{exit}_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8010.87,9486.63"/></edge>
                <junction id="X{i}" type="dead_end" incLanes="" intLanes=""/><junction id="Z{i}" type="dead_end" incLanes="{exit}_0" intLanes=""/>
                <connection from="{entry}" to="{exit}" fromLane="0" toLane="0" via=":J_{i}_0" {gate}/>
                <connection from=":J_{i}" to="{exit}" fromLane="0" toLane="0"/>
            "#));
        }
        let signal = if controlled {
            r#"<tlLogic id="J" type="static" programID="1" offset="0"><phase duration="30" state="GG"/><phase duration="30" state="rr"/></tlLogic>"#
        } else {
            ""
        };
        let kind = if controlled {
            "traffic_light"
        } else {
            "priority"
        };
        xml.push_str(&format!(r#"<junction id="J" type="{kind}" incLanes="A_0 B_0" intLanes=":J_0_0 :J_1_0"/>{signal}</net>"#));
        for (i, (id, road)) in roads.iter().enumerate() {
            due.push_str(&format!(r#"<vehicle id="{id}" type="passenger1" depart="{}" departPos="random" arrivalPos="random"><route edges="{road}"/></vehicle>"#,28800+i));
        }
        due.push_str("</routes>");
        convert_static_from_inputs(
            &xml,
            &format!("<additional>{signal}</additional>"),
            &profiles,
            [&due, "<routes/>", "<routes/>"],
            &TopologyConvertOptions::default(),
            ReportSource::unverified_unknown(),
        )
    };
    let a = ("h66789c1:1", "C");
    let b = (second.as_str(), "E");
    for demand in [a, b] {
        let result = run(true, &[demand]).unwrap();
        assert_eq!(result.topology.geometry_recovery.len(), 1);
    }
    let both = run(false, &[a, b]).unwrap();
    assert_eq!(both.topology.geometry_recovery.len(), 2);
    let message = run(true, &[a, b]).unwrap_err().to_string();
    assert!(
        message.contains("ApproximationNotConverged") || message.contains("DegenerateSegment"),
        "{message}"
    );
}
