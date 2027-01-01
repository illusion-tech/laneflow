//! 默认测试的分组（#1464）。每个组在一个并行的 job 里构建并执行，所有组正好分完
//! 默认测试的包，没有重复。组的顺序与组内包的顺序固定：计划输出的包清单按这个顺序
//! 排列，各组回报的覆盖清单按组的顺序拼接，两边不必再排序就能逐字相等。
//!
//! 分组按逐用例耗时定（运行 51146072376、51149136390）：runtime、lust-converter 加
//! synth-harness、compiler 各成一组，其余包合成一组。compiler 一个包的执行时间几乎全是
//! `regular_profile_workloads`；当时其余 20 个包合起来只有半分钟左右。

pub(super) struct Group {
    pub(super) name: &'static str,
    pub(super) packages: &'static [&'static str],
}

pub(super) static GROUPS: &[Group] = &[
    Group {
        name: "runtime",
        packages: &["laneflow-runtime"],
    },
    Group {
        name: "converter",
        packages: &["laneflow-lust-converter", "laneflow-synth-harness"],
    },
    Group {
        name: "compiler",
        packages: &["laneflow-compiler"],
    },
    Group {
        name: "rest",
        packages: &[
            "laneflow-bevy",
            "laneflow-format",
            "laneflow-format-mmap",
            "laneflow-static-contract",
            "laneflow-motion-kernel",
            "laneflow-passability",
            "laneflow-runtime-snapshot-wire",
            "laneflow-static-network",
            "laneflow-road-editing-wire",
            "laneflow-artifact-inspect",
            "laneflow-audit-test-support",
            "laneflow-corridor-generator",
            "laneflow-road-authoring",
            "laneflow-scenario",
            "laneflow-spatial",
            "laneflow-synth-generator",
            "laneflow-junction-generator",
            "laneflow-gate-summary",
            "laneflow-host-observe",
            "laneflow-os-probe",
            "laneflow-traffic-verification",
            "laneflow-web-demo",
            "xtask",
        ],
    },
];

pub(super) fn find(name: &str) -> Result<&'static Group, String> {
    GROUPS
        .iter()
        .find(|group| group.name == name)
        .ok_or_else(|| format!("未知的默认测试分组：{name:?}"))
}

/// 默认测试的全部包，按固定顺序排列。完整范围的回执与覆盖清单都写它，不写 `*`：
/// 各组回报的清单按组拼接后就是它。
pub(super) fn default_packages() -> String {
    GROUPS
        .iter()
        .flat_map(|group| group.packages.iter().copied())
        .collect::<Vec<_>>()
        .join(" ")
}

/// 包在固定顺序里的位置：先比组，再比组内顺序。
fn rank(package: &str) -> Option<(usize, usize)> {
    GROUPS.iter().enumerate().find_map(|(index, group)| {
        group
            .packages
            .iter()
            .position(|member| *member == package)
            .map(|position| (index, position))
    })
}

pub(super) fn canonical<'a>(packages: &[&'a str]) -> Result<Vec<&'a str>, String> {
    let mut ranked = packages
        .iter()
        .map(|package| {
            rank(package)
                .map(|rank| (rank, *package))
                .ok_or_else(|| format!("默认测试的包 {package:?} 不在任何分组里"))
        })
        .collect::<Result<Vec<_>, _>>()?;
    ranked.sort_unstable();
    Ok(ranked.into_iter().map(|(_, package)| package).collect())
}

/// 把执行范围收窄到一个组：`*` 取组的全部包，`[]` 仍是空，清单取交集。
pub(super) fn restrict(scope: &str, group: &Group) -> Result<String, String> {
    if scope == super::ALL {
        return Ok(group.packages.join(" "));
    }
    if scope == super::EMPTY {
        return Ok(super::EMPTY.to_owned());
    }
    let selected: Vec<&str> = scope.split(' ').collect();
    canonical(&selected)?;
    let packages: Vec<&str> = group
        .packages
        .iter()
        .copied()
        .filter(|package| selected.contains(package))
        .collect();
    Ok(if packages.is_empty() {
        super::EMPTY.to_owned()
    } else {
        packages.join(" ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_are_distinct_and_name_only_valid_default_packages() {
        let mut seen = Vec::new();
        for group in GROUPS {
            assert!(super::super::valid_package(group.name), "{}", group.name);
            for &package in group.packages {
                assert!(super::super::valid_package(package), "{package}");
                assert!(
                    !super::super::EXCLUDED_PACKAGES.contains(&package),
                    "{package} 由专项承载，不属于默认测试"
                );
                assert!(!seen.contains(&package), "{package} 出现在两个分组里");
                seen.push(package);
            }
        }
        let names: Vec<_> = GROUPS.iter().map(|group| group.name).collect();
        assert!(
            names
                .iter()
                .enumerate()
                .all(|(index, name)| !names[..index].contains(name))
        );
    }

    #[test]
    fn groups_cover_every_workspace_member_outside_the_specialist_packages() {
        let metadata = crate::ci_plan::cargo_metadata().unwrap();
        let workspace = crate::ci_plan::Workspace::parse(&metadata).unwrap();
        let members: Vec<&str> = workspace
            .roots
            .keys()
            .map(String::as_str)
            .filter(|name| !super::super::EXCLUDED_PACKAGES.contains(name))
            .collect();
        let grouped: Vec<&str> = GROUPS
            .iter()
            .flat_map(|group| group.packages.iter().copied())
            .collect();
        let mut missing = members.clone();
        missing.retain(|name| !grouped.contains(name));
        let mut unknown = grouped.clone();
        unknown.retain(|name| !members.contains(name));
        assert!(missing.is_empty(), "没有分组的默认测试包：{missing:?}");
        assert!(
            unknown.is_empty(),
            "分组里的包不是 workspace 成员：{unknown:?}"
        );
        assert_eq!(grouped.len(), members.len());
    }

    #[test]
    fn canonical_order_is_the_group_order_regardless_of_input_order() {
        let ordered = [
            "laneflow-runtime",
            "laneflow-synth-harness",
            "laneflow-compiler",
            "laneflow-bevy",
            "xtask",
        ];
        for shuffled in [
            [
                "xtask",
                "laneflow-bevy",
                "laneflow-synth-harness",
                "laneflow-compiler",
                "laneflow-runtime",
            ],
            [
                "laneflow-compiler",
                "xtask",
                "laneflow-runtime",
                "laneflow-bevy",
                "laneflow-synth-harness",
            ],
        ] {
            assert_eq!(canonical(&shuffled).unwrap(), ordered);
        }
        assert_eq!(
            canonical(&["laneflow-synth-harness", "laneflow-lust-converter"]).unwrap(),
            ["laneflow-lust-converter", "laneflow-synth-harness"]
        );
        assert!(canonical(&[]).unwrap().is_empty());
    }

    #[test]
    fn canonical_rejects_packages_outside_the_groups() {
        for unknown in [
            "laneflow-urban-harness",
            "laneflow-urban-generator",
            "serde",
            "",
            "a) | all()",
            "laneflow-runtime\nxtask",
        ] {
            let error = canonical(&["laneflow-runtime", unknown, "xtask"]).unwrap_err();
            assert!(error.contains(&format!("{unknown:?}")), "{error}");
        }
        assert!(canonical(&["xtask", "xtask"]).unwrap() == ["xtask", "xtask"]);
    }

    #[test]
    fn restrict_keeps_the_group_order_and_drops_packages_of_other_groups() {
        let rest = find("rest").unwrap();
        let converter = find("converter").unwrap();
        assert_eq!(
            restrict(super::super::ALL, converter).unwrap(),
            "laneflow-lust-converter laneflow-synth-harness"
        );
        assert_eq!(
            restrict(super::super::ALL, rest).unwrap(),
            rest.packages.join(" ")
        );
        assert_eq!(
            restrict(super::super::ALL, rest)
                .unwrap()
                .split(' ')
                .count(),
            rest.packages.len()
        );
        assert_eq!(
            restrict(super::super::EMPTY, rest).unwrap(),
            super::super::EMPTY
        );
        assert_eq!(
            restrict("laneflow-runtime xtask laneflow-synth-harness", converter).unwrap(),
            "laneflow-synth-harness"
        );
        assert_eq!(
            restrict("xtask laneflow-bevy laneflow-runtime", rest).unwrap(),
            "laneflow-bevy xtask"
        );
        assert_eq!(
            restrict("laneflow-runtime laneflow-compiler", rest).unwrap(),
            super::super::EMPTY
        );
        assert_eq!(
            restrict("laneflow-compiler", converter).unwrap(),
            super::super::EMPTY
        );
        // 范围里有不在分组内的包时整体报错，不悄悄丢掉。
        for scope in [
            "laneflow-urban-harness xtask",
            "xtask nope",
            "xtask  laneflow-bevy",
        ] {
            assert!(restrict(scope, rest).is_err(), "{scope:?}");
        }
        assert!(find("Runtime").is_err());
        assert!(find("").is_err());
        assert!(find("rest ").is_err());
    }

    #[test]
    fn group_subsets_join_back_to_the_planned_scope() {
        // 汇总只做一件事：把各组非空的覆盖清单按组的顺序用空格拼起来。拼出来的必须
        // 等于计划回执里的包清单；完整范围对应全部默认测试包。
        let joined = |planned: &str| {
            GROUPS
                .iter()
                .map(|group| restrict(planned, group).unwrap())
                .filter(|subset| subset != super::super::EMPTY)
                .collect::<Vec<_>>()
                .join(" ")
        };
        assert_eq!(joined(super::super::ALL), default_packages());
        let total: usize = GROUPS.iter().map(|group| group.packages.len()).sum();
        assert_eq!(default_packages().split(' ').count(), total);
        // 各组对空范围都回报空，拼接后也是空。
        assert_eq!(joined(super::super::EMPTY), "");
        // 受影响的包不论按什么顺序报上来，计划给出的清单都是固定顺序；拼接后逐字相同。
        let names = |list: &[&str]| list.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        for affected in [
            vec!["xtask", "laneflow-compiler"],
            vec!["xtask", "laneflow-bevy", "laneflow-synth-harness"],
            vec![
                "xtask",
                "laneflow-spatial",
                "laneflow-runtime",
                "laneflow-bevy",
            ],
            vec![
                "laneflow-lust-converter",
                "laneflow-runtime-snapshot-wire",
                "laneflow-spatial",
            ],
        ] {
            let planned = super::super::scope(false, &names(&affected)).unwrap();
            assert_eq!(joined(&planned), planned, "{affected:?}");
        }
        assert_eq!(
            super::super::scope(
                false,
                &names(&["xtask", "laneflow-bevy", "laneflow-synth-harness"])
            )
            .unwrap(),
            "laneflow-synth-harness laneflow-bevy xtask"
        );
    }
}
