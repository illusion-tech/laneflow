use std::{
    io::{self, Write},
    path::PathBuf,
};

use laneflow_lust_converter::{
    DirectionProfile, GroupAssessmentOptions, LUST_COMMIT, LUST_REPOSITORY, LUST_TAG,
    RouteAuditHost, SourceShapeRecovery, assess_groups, audit_routes_with_geometry, convert,
    verify_source,
};

fn main() {
    if let Err(error) = run() {
        eprintln!("error: {error}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), String> {
    let mut arguments = std::env::args_os().skip(1);
    let command = arguments
        .next()
        .and_then(|value| value.into_string().ok())
        .ok_or_else(usage)?;

    match command.as_str() {
        "verify-source" => {
            let flag = arguments
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or_else(usage)?;
            let path = arguments.next().map(PathBuf::from).ok_or_else(usage)?;
            if flag != "--source-dir" || arguments.next().is_some() {
                return Err(usage());
            }
            let verified = verify_source(&path).map_err(|error| error.to_string())?;
            println!(
                "verify-source ok: {} pinned files under {} (LuST {} @ {})",
                verified.files().len(),
                verified.source_dir().display(),
                LUST_TAG,
                &LUST_COMMIT[..12]
            );
            println!("repository: {LUST_REPOSITORY}");
            for file in verified.files() {
                println!(
                    "  {}  {}  sha256:{}",
                    file.bytes(),
                    file.relative_path(),
                    file.sha256_hex()
                );
            }
            Ok(())
        }
        "audit-routes" => {
            if arguments.next().as_deref() != Some(std::ffi::OsStr::new("--source-dir")) {
                return Err(usage());
            }
            let path = arguments.next().map(PathBuf::from).ok_or_else(usage)?;
            let mut policy = None;
            let mut step = None;
            let mut direction = None;
            let mut source_shape = None;
            while let Some(flag) = arguments.next() {
                let value = arguments
                    .next()
                    .and_then(|value| value.into_string().ok())
                    .ok_or_else(usage)?;
                match flag.to_str() {
                    Some("--direction-profile") if direction.is_none() => {
                        direction = Some(
                            value
                                .parse::<DirectionProfile>()
                                .map_err(|e| format!("invalid direction profile: {e}"))?,
                        );
                    }
                    Some("--source-shape-recovery") if source_shape.is_none() => {
                        source_shape = Some(
                            value
                                .parse::<SourceShapeRecovery>()
                                .map_err(|e| format!("invalid source shape recovery: {e}"))?,
                        );
                    }
                    Some("--policy-id") if policy.is_none() => {
                        policy = Some(
                            value
                                .parse()
                                .map_err(|e| format!("invalid policy id: {e}"))?,
                        );
                    }
                    Some("--step-ms") if step.is_none() => {
                        step = Some(
                            value
                                .parse()
                                .map_err(|e| format!("invalid fixed step: {e}"))?,
                        );
                    }
                    _ => return Err(usage()),
                }
            }
            let host = RouteAuditHost {
                policy,
                fixed_delta_time_ms: step
                    .unwrap_or_else(|| RouteAuditHost::default().fixed_delta_time_ms),
            };
            let report = audit_routes_with_geometry(
                &path,
                host,
                direction.unwrap_or_default(),
                source_shape.unwrap_or_default(),
            )
            .map_err(|e| e.to_string())?;
            let mut output = io::BufWriter::new(io::stdout().lock());
            serde_json::to_writer(&mut output, &report).map_err(|e| e.to_string())?;
            writeln!(output)
                .and_then(|()| output.flush())
                .map_err(|e| e.to_string())?;
            if !report.all_registered() {
                return Err("route audit incomplete; see the per-vehicle report".into());
            }
            Ok(())
        }
        "assess-groups" => {
            if arguments.next().as_deref() != Some(std::ffi::OsStr::new("--source-dir")) {
                return Err(usage());
            }
            let path = arguments.next().map(PathBuf::from).ok_or_else(usage)?;
            let mut options = GroupAssessmentOptions::default();
            let mut direction = false;
            let mut source_shape = false;
            let mut junction_geometry = false;
            while let Some(flag) = arguments.next() {
                let mut value = || {
                    arguments
                        .next()
                        .and_then(|value| value.into_string().ok())
                        .ok_or_else(usage)
                };
                match flag.to_str() {
                    Some("--direction-profile") if !direction => {
                        direction = true;
                        options.direction_profile = value()?
                            .parse()
                            .map_err(|e| format!("invalid direction profile: {e}"))?;
                    }
                    Some("--source-shape-recovery") if !source_shape => {
                        source_shape = true;
                        options.source_shape_recovery = value()?
                            .parse()
                            .map_err(|e| format!("invalid source shape recovery: {e}"))?;
                    }
                    Some("--gap-acceptance") if options.gap_acceptance.is_none() => {
                        options.gap_acceptance = Some(
                            value()?
                                .parse()
                                .map_err(|e| format!("invalid gap acceptance: {e}"))?,
                        );
                    }
                    Some("--junction-geometry") if !junction_geometry => {
                        junction_geometry = true;
                        options.junction_geometry = value()?
                            .parse()
                            .map_err(|e| format!("invalid junction geometry: {e}"))?;
                    }
                    Some("--lane-deviation-limit-mm")
                        if options.lane_deviation_limit_mm.is_none() =>
                    {
                        options.lane_deviation_limit_mm = Some(
                            value()?
                                .parse()
                                .map_err(|e| format!("invalid lane deviation limit: {e}"))?,
                        );
                    }
                    Some("--skip-source-controls") if !options.skip_source_controls => {
                        options.skip_source_controls = true;
                    }
                    Some("--junction") => {
                        options.junctions.insert(value()?);
                    }
                    _ => return Err(usage()),
                }
            }
            let report = assess_groups(&path, options).map_err(|e| e.to_string())?;
            report
                .write_json(io::BufWriter::new(io::stdout().lock()))
                .map_err(|e| e.to_string())?;
            if let Some(total) = report.partial_of() {
                eprintln!(
                    "assess-groups: partial assessment, {} of {total} source groups selected; counts do not describe the whole network",
                    report.groups()
                );
            }
            eprintln!(
                "assess-groups: {} of {} source groups converted; {} external lanes read back, largest deviation {} mm, {} newly overlapping lane pairs",
                report.converted_groups(),
                report.groups(),
                report.lanes_checked(),
                report.max_lane_deviation_mm(),
                report.new_lane_overlaps()
            );
            let (positions, roads) = report.missing_arrivals();
            eprintln!(
                "assess-groups: {positions} requested arrival positions on {roads} roads have no published lane"
            );
            if let Some((connected, total)) = report.maneuvers_connected() {
                eprintln!("assess-groups: {connected} of {total} maneuvers have a connection");
            }
            Ok(())
        }
        "convert" => {
            let flag = arguments
                .next()
                .and_then(|value| value.into_string().ok())
                .ok_or_else(usage)?;
            let path = arguments.next().map(PathBuf::from).ok_or_else(usage)?;
            if flag != "--config" || arguments.next().is_some() {
                return Err(usage());
            }
            let outputs = convert(&path).map_err(|error| error.to_string())?;
            if outputs.static_tar.is_some() {
                println!(
                    "convert ok: wrote static/source bundles under {}",
                    outputs.output_dir.display()
                );
            } else {
                println!(
                    "convert ok: wrote diagnostic artifacts (survey + source tar; no static bundle) under {}",
                    outputs.output_dir.display()
                );
            }
            if let Some(profiles) = &outputs.profiles_lfps {
                println!("  {}", profiles.display());
            }
            if let Some(network_lfca) = &outputs.network_lfca {
                println!("  {}", network_lfca.display());
            }
            if let Some(routes) = &outputs.routes {
                println!("  {}", routes.display());
            }
            println!("  {}", outputs.manifest.display());
            println!("  {}", outputs.conversion_report.display());
            if let Some(path) = outputs.infeasibility_survey {
                println!("  {}", path.display());
            }
            println!("  {}", outputs.source_tar.display());
            if let Some(static_tar) = &outputs.static_tar {
                println!("  {}", static_tar.display());
            }
            println!("  {}", outputs.semantic_provenance.display());
            println!("  {}", outputs.build_provenance.display());
            Ok(())
        }
        _ => Err(usage()),
    }
}

fn usage() -> String {
    "usage: laneflow-lust-converter <verify-source --source-dir <path> | audit-routes --source-dir <path> [--policy-id <stable-id>] [--step-ms <ms>] [--direction-profile <2deg|5deg>] [--source-shape-recovery <strict|50cm>] | assess-groups --source-dir <path> [--direction-profile <2deg|5deg>] [--source-shape-recovery <strict|50cm>] [--gap-acceptance <urban-conservative-v1>] [--junction-geometry <regenerated|source>] [--lane-deviation-limit-mm <mm>] [--skip-source-controls] [--junction <id>]... | convert --config <path>>"
        .to_owned()
}
