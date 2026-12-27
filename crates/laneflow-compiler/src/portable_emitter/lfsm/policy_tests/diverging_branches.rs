//! 分流邻接关系的读回：格式层与共享静态路网各自拒绝不满足闭合条件的制品。

use super::*;
use crate::diverging_branch::tests::{
    Network, cut_loop_with_exit, forked_turn, oblique, outer_curve_with_fork,
    parallel_from_the_exit, random_networks, self_loop_with_exit,
};
use laneflow_format::{FormatErrorClass, check_canonical_network_input};
use laneflow_static_contract::LaneEdgeOrdinal;
use laneflow_static_network::{
    BuildError, BuildStructure, SharedNetworkBuildLimits, SharedNetworkBuildOptions,
    SharedNetworkRevision, SpatialBuildOption, build_shared_network_revision,
};

const LIMITS: SharedNetworkBuildLimits =
    SharedNetworkBuildLimits::new(64 * 1_024 * 1_024, 16 * 1_024 * 1_024);

const FOLLOWER: u16 = 2;
const LEADER: u16 = 3;
const CLEARANCE: u16 = 4;
const ADVANCE: u16 = 5;

fn emit(output: &CompilationOutput) -> OwnedObject {
    let candidate = emit_portable_candidate(
        output,
        &PortableEmissionProvenance::try_new("diverging-branch-readback").unwrap(),
        FormatLimits::HARD,
        PortableDiffBase::Genesis,
    )
    .unwrap();
    own_object(
        candidate.canonical_artifact().bytes(),
        PortableObjectKind::CanonicalArtifact,
    )
}

fn compiled(network: &Network) -> OwnedObject {
    emit(&network.compile().ok().unwrap())
}

fn rows(object: &mut OwnedObject) -> &mut [OwnedRow] {
    &mut object.sections[3].tables[5].rows
}

/// 增删行；表按定长切片保存，须整体替换。
fn edit_rows(object: &mut OwnedObject, edit: impl FnOnce(&mut Vec<OwnedRow>)) {
    let table = &mut object.sections[3].tables[5].rows;
    let mut rows = table.to_vec();
    edit(&mut rows);
    *table = rows.into();
}

fn branch(row: &mut OwnedRow, tag: u16) -> &mut Box<[u32]> {
    let OwnedValue::OrdinalVectorU32(edges) = value(row, tag) else {
        panic!("分支是序号向量");
    };
    edges
}

fn number(row: &mut OwnedRow, tag: u16) -> &mut u32 {
    let OwnedValue::U32(number) = value(row, tag) else {
        panic!("字段是 u32");
    };
    number
}

fn format_rejects(
    network: &Network,
    expected: FormatErrorClass,
    change: impl Fn(&mut OwnedObject),
) {
    let mut object = compiled(network);
    change(&mut object);
    let error = preflight_object_values(
        &bytes(&object),
        PortableObjectKind::CanonicalArtifact,
        FormatLimits::HARD,
    )
    .expect_err("格式层应拒绝");
    assert_eq!(error.class(), expected, "{error:?}");
}

fn build(
    object: &OwnedObject,
    spatial: SpatialBuildOption,
) -> Result<Arc<SharedNetworkRevision>, BuildError> {
    // 重算修订标识，使改动到达共享路网构建，而不是被完整性检查挡住。
    let mut object = object.clone();
    let revision = network_revision(&bytes(&object), FormatLimits::HARD).unwrap();
    set_lfca_network_revision(&mut object, revision).unwrap();
    let bytes = bytes(&object);
    let checked = check_canonical_network_input(&*bytes, FormatLimits::HARD).unwrap();
    build_shared_network_revision(checked, SharedNetworkBuildOptions::new(spatial, LIMITS))
}

fn build_rejects(network: &Network, change: impl Fn(&mut OwnedObject)) {
    let mut object = compiled(network);
    build(&object, SpatialBuildOption::Omit).unwrap();
    change(&mut object);
    for spatial in [
        SpatialBuildOption::Omit,
        SpatialBuildOption::RetainAvailable,
    ] {
        assert_eq!(
            build(&object, spatial).err(),
            Some(BuildError::InputInvariant {
                structure: BuildStructure::DivergingBranches,
            })
        );
    }
}

#[test]
fn format_rejects_each_unclosed_row() {
    use FormatErrorClass::{BindingMismatch, NonCanonicalValue};
    let network = oblique();
    for tag in [FOLLOWER, LEADER] {
        format_rejects(&network, BindingMismatch, |object| {
            *branch(&mut rows(object)[0], tag) = Box::default();
        });
    }
    format_rejects(&network, BindingMismatch, |object| {
        let row = &mut rows(object)[0];
        *branch(row, LEADER) = branch(row, FOLLOWER).clone();
    });
    format_rejects(&network, NonCanonicalValue, |object| {
        let row = &mut rows(object)[0];
        *number(row, CLEARANCE) = 0;
        *number(row, ADVANCE) = 0;
    });
    format_rejects(&network, NonCanonicalValue, |object| {
        let row = &mut rows(object)[0];
        *number(row, ADVANCE) = *number(row, CLEARANCE) + 1;
    });
}

#[test]
fn format_requires_strictly_increasing_rows() {
    for network in [oblique(), forked_turn()] {
        let count = rows(&mut compiled(&network)).len();
        for index in 1..count {
            format_rejects(&network, FormatErrorClass::BindingMismatch, |object| {
                rows(object).swap(index - 1, index);
            });
            format_rejects(&network, FormatErrorClass::BindingMismatch, |object| {
                edit_rows(object, |rows| rows.insert(index, rows[index].clone()));
            });
        }
    }
}

#[test]
fn format_requires_geometry_but_accepts_an_empty_vehicle_table() {
    let row = rows(&mut compiled(&oblique()))[0].clone();
    let mut flat = oblique();
    flat.geometry = false;
    let mut vacant = oblique();
    vacant.widths.clear();
    let mut object = compiled(&vacant);
    assert_eq!(rows(&mut object).len(), 2);
    build(&object, SpatialBuildOption::RetainAvailable).unwrap();
    {
        let network = flat;
        let mut object = compiled(&network);
        assert!(rows(&mut object).is_empty());
        build(&object, SpatialBuildOption::RetainAvailable).unwrap();
        format_rejects(&network, FormatErrorClass::BindingMismatch, |object| {
            edit_rows(object, |rows| rows.push(row.clone()));
        });
    }
}

#[test]
fn shared_network_rejects_branches_outside_legal_connections() {
    let network = forked_turn();
    let lane_count = u32::try_from(compiled(&network).sections[2].tables[3].rows.len()).unwrap();
    // 共用边或分支边不存在。
    build_rejects(&network, |object| {
        let last = rows(object).last_mut().unwrap();
        *number(last, 1) = lane_count;
    });
    for tag in [FOLLOWER, LEADER] {
        build_rejects(&network, |object| {
            let row = rows(object).last_mut().unwrap();
            *branch(row, tag).last_mut().unwrap() = lane_count;
        });
    }
    // 分支首边不是共用边的后继：改成共用边自己。
    build_rejects(&network, |object| {
        let row = rows(object).last_mut().unwrap();
        let shared = *number(row, 1);
        branch(row, LEADER)[0] = shared;
    });
    // 分支中途跳过一条边。
    let long_leader = rows(&mut compiled(&network))
        .iter_mut()
        .position(|row| branch(row, LEADER).len() == 2)
        .unwrap();
    build_rejects(&network, |object| {
        let row = &mut rows(object)[long_leader];
        let skipped = branch(row, LEADER)[1..].into();
        *branch(row, LEADER) = skipped;
    });
}

#[test]
fn shared_network_rejects_an_edge_repeated_within_a_branch() {
    // `loop-a` 与 `loop-b` 首尾相接，分支绕回走过的边时各段连接都合法。
    let network = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["through", "loop-a"])
        .edge("through", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("loop-a", &[[0.0, 0.0], [20.0, 20.0]], &["loop-b"])
        .edge(
            "loop-b",
            &[[20.0, 20.0], [0.0, 20.0], [0.0, 0.0]],
            &["loop-a"],
        );
    let output = network.compile().ok().unwrap();
    let successors = |edge: u32| {
        let lir = output.lir().unit();
        let edge = &lir.lane_edges[edge as usize];
        lir.lane_edge_successors[edge.successors.as_usize_range()].to_vec()
    };
    let mut object = emit(&output);
    let (index, first, second) = rows(&mut object)
        .iter_mut()
        .enumerate()
        .find_map(|(index, row)| {
            let first = branch(row, FOLLOWER)[0];
            successors(first)
                .first()
                .map(|second| (index, first, second.raw()))
        })
        .unwrap();
    // 绕到第二条边仍是一条合法分支，再回到第一条边则重复。
    *branch(&mut rows(&mut object)[index], FOLLOWER) = [first, second].into();
    build(&object, SpatialBuildOption::Omit).unwrap();
    build_rejects(&network, |object| {
        *branch(&mut rows(object)[index], FOLLOWER) = [first, second, first].into();
    });
}

#[test]
fn shared_network_lets_a_branch_pass_the_shared_edge_once() {
    // 环路的最后一条边驶回共用边，再绕一圈时各段连接仍都合法。
    let network = Network::new()
        .edge("entry", &[[-50.0, 0.0], [0.0, 0.0]], &["through", "loop-a"])
        .edge("through", &[[0.0, 0.0], [100.0, 0.0]], &[])
        .edge("loop-a", &[[0.0, 0.0], [20.0, 20.0]], &["loop-b"])
        .edge(
            "loop-b",
            &[[20.0, 20.0], [-50.0, 20.0], [-50.0, 0.0]],
            &["entry"],
        );
    let output = network.compile().ok().unwrap();
    let successor = |edge: u32| {
        let lir = output.lir().unit();
        let edge = &lir.lane_edges[edge as usize];
        let successors = &lir.lane_edge_successors[edge.successors.as_usize_range()];
        successors.first().map(|next| next.raw())
    };
    let mut object = emit(&output);
    let (index, first, second) = rows(&mut object)
        .iter_mut()
        .enumerate()
        .find_map(|(index, row)| {
            let first = branch(row, FOLLOWER)[0];
            successor(first).map(|second| (index, first, second))
        })
        .unwrap();
    let shared = *number(&mut rows(&mut object)[index], 1);
    assert_eq!(successor(second), Some(shared));
    *branch(&mut rows(&mut object)[index], FOLLOWER) = [first, second, shared].into();
    build(&object, SpatialBuildOption::Omit).unwrap();
    build_rejects(&network, |object| {
        *branch(&mut rows(object)[index], FOLLOWER) = [first, second, shared, first].into();
    });
}

#[test]
fn shared_network_requires_the_clearance_on_the_last_leader_edge() {
    let network = forked_turn();
    let mut object = compiled(&network);
    let index = rows(&mut object)
        .iter_mut()
        .position(|row| branch(row, LEADER).len() == 2)
        .unwrap();
    let [first, last] = *branch(&mut rows(&mut object)[index], LEADER).clone() else {
        panic!("前车分支有两条边");
    };
    let output = network.compile().ok().unwrap();
    let length = |edge: u32| output.lir().unit().lane_edges[edge as usize].length_mm;
    let before = length(first);
    let end = before + length(last);
    for clearance in [before, end + 1] {
        build_rejects(&network, |object| {
            let row = &mut rows(object)[index];
            *number(row, CLEARANCE) = clearance;
            *number(row, ADVANCE) = 0;
        });
    }
    for clearance in [before + 1, end] {
        let row = &mut rows(&mut object)[index];
        *number(row, CLEARANCE) = clearance;
        *number(row, ADVANCE) = 0;
        build(&object, SpatialBuildOption::Omit).unwrap();
    }
}

#[test]
fn shared_network_accepts_every_compiled_relation() {
    let networks = random_networks().into_iter().chain([
        oblique(),
        forked_turn(),
        parallel_from_the_exit(),
        self_loop_with_exit(12.0),
        cut_loop_with_exit(12.0, 5),
        cut_loop_with_exit(12.0, 6),
        cut_loop_with_exit(30.0, 3),
        cut_loop_with_exit(30.0, 4),
        outer_curve_with_fork(2.49, None),
        outer_curve_with_fork(2.5, Some(13.5)),
    ]);
    for network in networks {
        let object = compiled(&network);
        for spatial in [
            SpatialBuildOption::Omit,
            SpatialBuildOption::RetainAvailable,
        ] {
            let revision = build(&object, spatial).unwrap();
            assert!(revision.traffic().diverging_branches().row_count() >= 2);
        }
    }
}

#[test]
fn shared_network_requires_a_row_for_every_pair_of_routes() {
    for network in [oblique(), forked_turn()] {
        let count = rows(&mut compiled(&network)).len();
        for index in 0..count {
            build_rejects(&network, |object| {
                edit_rows(object, |rows| {
                    rows.remove(index);
                });
            });
        }
        build_rejects(&network, |object| edit_rows(object, Vec::clear));
    }
}

#[test]
fn shared_network_exposes_the_compiled_relation_in_both_spatial_modes() {
    for network in [oblique(), forked_turn()] {
        let output = network.compile().ok().unwrap();
        let lir = output.lir().unit();
        let expected: Vec<_> = lir
            .diverging_branches
            .iter()
            .map(|row| {
                (
                    row.shared_edge,
                    &lir.diverging_branch_edges[row.follower.as_usize_range()],
                    &lir.diverging_branch_edges[row.leader.as_usize_range()],
                    row.clearance_mm,
                    row.projection_advance_mm,
                )
            })
            .collect();
        assert!(!expected.is_empty());
        let object = emit(&output);
        for spatial in [
            SpatialBuildOption::Omit,
            SpatialBuildOption::RetainAvailable,
        ] {
            let revision = build(&object, spatial).unwrap();
            let branches = revision.traffic().diverging_branches();
            assert_eq!(branches.row_count() as usize, expected.len());
            assert!(branches.retained_logical_bytes() > 0);
            let actual: Vec<_> = (0..lir.lane_edges.len() as u32)
                .map(LaneEdgeOrdinal::from_raw)
                .flat_map(|shared| {
                    branches.branches(shared).map(move |row| {
                        (
                            shared,
                            row.follower_branch(),
                            row.leader_branch(),
                            row.clearance_millimetres(),
                            row.projection_advance_millimetres(),
                        )
                    })
                })
                .collect();
            assert_eq!(actual, expected);
        }
    }
}
