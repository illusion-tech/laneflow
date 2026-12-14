//! 保留同一赋值的全部程序。只有实际 LFCA 读回要求共同站位对应时才补固定邻道。
use super::*;
use std::cell::RefCell;

pub(super) fn prepare<'a>(
    traffic: &'a TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
    corridors: &Groups<'a>,
    component: Component<'a>,
    reject: &impl Fn(ModelFault, &str) -> Error,
) -> Result<impl FnMut(&RecoveryMode<'_>) -> Result<Vec<u8>>> {
    let build = move |mut component: Component<'a>| {
        let fixed = members(corridors, &component.edges);

        let fixed_ids = fixed.iter().flatten().copied().collect::<BTreeSet<_>>();
        component.edges.extend(fixed_ids.iter().copied());
        let part = component.clip(traffic);
        let local_groups = corridors::parallel_groups(&part.lane_graph.edges, geometry, arrivals)?;
        if members(&local_groups, &component.edges) != fixed {
            return Err(reject(
                ModelFault::RecoveryComponentRejected,
                "fixed corridor membership changed in the component",
            ));
        }
        let control = if fixed_ids.is_empty() {
            None
        } else {
            let lanes = Component {
                edges: fixed_ids.clone(),
                ..Default::default()
            }
            .clip(traffic);
            let (artifact, cuts) = compile_graph(
                &lanes,
                geometry,
                None,
                &[],
                &RecoveryMode::Assignment(&[]),
                internal,
                arrivals,
            )?;
            Some(FixedGeometry::read(&lanes, &fixed_ids, &artifact, &cuts)?)
        };
        Ok((component, part, fixed_ids, control))
    };
    let mut initial = build(component)?;
    let mut verifying = false;
    Ok(move |mode: &RecoveryMode<'_>| {
        // 被拒赋值的邻域不可改变下一个赋值的选择。首次成功后，
        // 两次复编锁定最终局部图和同一份走廊对照，不再收集缺项。
        let mut extended = None;
        loop {
            let (component, part, fixed_ids, control) = extended.as_ref().unwrap_or(&initial);
            let missing = RefCell::new(BTreeSet::new());
            let probe = EdgeGeometry {
                mapping_neighbors: (!verifying).then_some(&missing),
                ..geometry
            };
            let trial = compile_graph(part, probe, None, &[], mode, internal, arrivals);
            let missing = missing.into_inner();
            if matches!(
                &trial,
                Err(Error::Validation {
                    fault: CheckFault::LocalNeighborMissing,
                    ..
                })
            ) && !missing.is_empty()
            {
                let next = shape::include_mapping_neighbors(
                    traffic,
                    geometry,
                    component.clone(),
                    &missing,
                )?;
                // 每次严格增加边数，且只恢复已有赋值的读回范围，不增加搜索变量。
                if next.edges.len() <= component.edges.len() || next.failed != component.failed {
                    return Err(mismatch_in(
                        CheckFault::RecoveryInputInconsistent,
                        "contact neighbors",
                        "additional failed or unavailable lane",
                    ));
                }
                extended = Some(build(next)?);
                continue;
            }
            let (artifact, cuts) = trial?;
            if let Some(before) = control {
                let after = FixedGeometry::read(part, fixed_ids, &artifact, &cuts)?;
                if before != &after {
                    return Err(reject(
                        ModelFault::RecoveryComponentRejected,
                        "fixed corridor geometry or handoff windows changed",
                    ));
                }
            }
            if let Some(qualified) = extended {
                initial = qualified;
            }
            verifying = true;
            return Ok(artifact.network_lfca);
        }
    })
}
