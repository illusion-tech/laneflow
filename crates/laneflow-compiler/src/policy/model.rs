//! 只读声明语义在各编译阶段仅改写有类型引用。
use crate::{GateInterpretation, GateProhibition, RegulationIdentity};
use laneflow_static_contract::RightOfWayPolicySetId;
use std::sync::Arc;

/// 策略证据条目：键、定位符与可选描述。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Evidence {
    pub key: Arc<str>,
    pub locator: Arc<str>,
    pub description: Option<Arc<str>>,
}
/// 冲突通行的间隙参数档；时长均为毫秒。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Gap {
    pub key: Arc<str>,
    pub parameter_version: Arc<str>,
    pub lead_ms: u64,
    pub lag_ms: u64,
    pub clearance_ms: u64,
}
/// 参与者流让行规则；`stream`、`yield_to`、`classes` 的类型随编译阶段改写。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct StreamRule<S, C> {
    pub key: Arc<str>,
    pub stream: S,
    pub classes: Option<Box<[C]>>,
    pub priority: i32,
    pub yield_to: Box<[S]>,
    pub gap: Option<Arc<str>>,
    pub evidence: Box<[Arc<str>]>,
}
/// 机动门通行规则；`gate`、`classes` 的类型随编译阶段改写。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct GateRule<G, C> {
    pub key: Arc<str>,
    pub gate: G,
    pub classes: Option<Box<[C]>>,
    pub interpretation: GateInterpretation,
    pub prohibition: GateProhibition,
    pub evidence: Box<[Arc<str>]>,
}
/// 一份完整的路权策略集；`G`/`S`/`C` 引用类型随编译阶段改写。
#[derive(Debug, PartialEq)]
pub(crate) struct PolicySet<G, S, C> {
    pub id: RightOfWayPolicySetId,
    pub namespace: Arc<str>,
    pub key: Arc<str>,
    pub regulation: RegulationIdentity<Arc<str>>,
    pub evidence: Box<[Evidence]>,
    pub gaps: Box<[Gap]>,
    pub streams: Box<[StreamRule<S, C>]>,
    pub gates: Box<[GateRule<G, C>]>,
}
/// 策略在编译单元内的来源序号（模块与声明下标）。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PolicyOrigin {
    pub module: u32,
    pub declaration: u32,
}
/// 策略集与其来源序号的绑定记录。
#[derive(Debug, PartialEq)]
pub(crate) struct PolicyRecord<G, S, C> {
    pub value: PolicySet<G, S, C>,
    pub origin: PolicyOrigin,
}

impl<G: Copy, S: Copy, C: Copy> PolicySet<G, S, C> {
    /// 按封闭规则估算策略的规范逻辑字节数（饱和算术）。
    pub(crate) fn logical_bytes(&self) -> u64 {
        let text = |s: &str| 4_u64.saturating_add(s.len() as u64);
        let strings = |v: &[Arc<str>]| v.iter().fold(4_u64, |n, s| n.saturating_add(text(s)));
        let classes = |v: &Option<Box<[C]>>| {
            1_u64.saturating_add(v.as_ref().map_or(0, |v| {
                4_u64.saturating_add((v.len() as u64).saturating_mul(4))
            }))
        };
        let mut n = 4_u64
            + 16
            + 8
            + 16
            + text(&self.regulation.jurisdiction)
            + text(&self.regulation.version)
            + 1
            + self.regulation.source.as_ref().map_or(0, |s| text(s));
        for v in &self.evidence {
            n = n
                .saturating_add(text(&v.key))
                .saturating_add(text(&v.locator))
                .saturating_add(1 + v.description.as_ref().map_or(0, |s| text(s)));
        }
        for v in &self.gaps {
            n = n
                .saturating_add(text(&v.key))
                .saturating_add(text(&v.parameter_version))
                .saturating_add(24);
        }
        for v in &self.streams {
            n = n
                .saturating_add(text(&v.key))
                .saturating_add(classes(&v.classes))
                .saturating_add(13)
                .saturating_add((v.yield_to.len() as u64).saturating_mul(4))
                .saturating_add(v.gap.as_ref().map_or(0, |s| text(s)))
                .saturating_add(strings(&v.evidence));
        }
        for v in &self.gates {
            n = n
                .saturating_add(text(&v.key))
                .saturating_add(classes(&v.classes))
                .saturating_add(6)
                .saturating_add(strings(&v.evidence));
        }
        n
    }
    /// 把 `gate`/`stream`/`class` 引用逐类映射到新类型，所有新数组由共同 payload 授予创建。
    pub(crate) fn map_granted<G2, S2, C2>(
        &self,
        payloads: &mut crate::ledger::PayloadGrant,
        gate: impl Fn(G) -> G2,
        stream: impl Fn(S) -> S2,
        class: impl Fn(C) -> C2,
    ) -> Result<PolicySet<G2, S2, C2>, crate::ledger::LedgerError> {
        Ok(PolicySet {
            id: self.id,
            namespace: Arc::clone(&self.namespace),
            key: Arc::clone(&self.key),
            regulation: self.regulation.clone(),
            evidence: payloads.boxed(self.evidence.iter().cloned())?,
            gaps: payloads.boxed(self.gaps.iter().cloned())?,
            streams: payloads.try_build_boxed(
                self.streams.len(),
                |payloads, values| -> Result<(), crate::ledger::LedgerError> {
                    for v in &self.streams {
                        values.push(StreamRule {
                            key: Arc::clone(&v.key),
                            stream: stream(v.stream),
                            classes: v
                                .classes
                                .as_ref()
                                .map(|v| payloads.boxed(v.iter().map(|v| class(*v))))
                                .transpose()?,
                            priority: v.priority,
                            yield_to: payloads.boxed(v.yield_to.iter().map(|v| stream(*v)))?,
                            gap: v.gap.clone(),
                            evidence: payloads.boxed(v.evidence.iter().cloned())?,
                        })?;
                    }
                    Ok(())
                },
            )?,
            gates: payloads.try_build_boxed(
                self.gates.len(),
                |payloads, values| -> Result<(), crate::ledger::LedgerError> {
                    for v in &self.gates {
                        values.push(GateRule {
                            key: Arc::clone(&v.key),
                            gate: gate(v.gate),
                            classes: v
                                .classes
                                .as_ref()
                                .map(|v| payloads.boxed(v.iter().map(|v| class(*v))))
                                .transpose()?,
                            interpretation: v.interpretation,
                            prohibition: v.prohibition,
                            evidence: payloads.boxed(v.evidence.iter().cloned())?,
                        })?;
                    }
                    Ok(())
                },
            )?,
        })
    }
    /// 统计策略的记录数：声明、成员及逐条引用明细（饱和算术）。
    pub(crate) fn records(&self) -> u64 {
        let mut count = 1_u64
            .saturating_add(self.evidence.len() as u64)
            .saturating_add(self.gaps.len() as u64)
            .saturating_add(self.streams.len() as u64)
            .saturating_add(self.gates.len() as u64);
        for v in &self.streams {
            count = count
                .saturating_add(v.classes.as_ref().map_or(0, |v| v.len()) as u64)
                .saturating_add(v.yield_to.len() as u64)
                .saturating_add(v.evidence.len() as u64);
        }
        for v in &self.gates {
            count = count
                .saturating_add(v.classes.as_ref().map_or(0, |v| v.len()) as u64)
                .saturating_add(v.evidence.len() as u64);
        }
        count
    }
    /// 策略本体之外、由各层动态数组持有的堆字节数（饱和算术）。
    ///
    /// 不含 `PolicySet` 本体：本体随外层记录表计费；共享 `Arc<str>` 只在 backing owner
    /// 处计费，本层浅克隆不重复计费，真正的拥有型副本由各自分配入口计费。
    pub(crate) fn inner_bytes(&self) -> u64 {
        let mut count = 0_u64;
        count = count
            .saturating_add(
                (self.evidence.len() as u64).saturating_mul(size_of::<Evidence>() as u64),
            )
            .saturating_add((self.gaps.len() as u64).saturating_mul(size_of::<Gap>() as u64))
            .saturating_add(
                (self.streams.len() as u64).saturating_mul(size_of::<StreamRule<S, C>>() as u64),
            )
            .saturating_add(
                (self.gates.len() as u64).saturating_mul(size_of::<GateRule<G, C>>() as u64),
            );
        for v in &self.streams {
            count = count
                .saturating_add(
                    (v.classes.as_ref().map_or(0, |v| v.len()) as u64)
                        .saturating_mul(size_of::<C>() as u64),
                )
                .saturating_add((v.yield_to.len() as u64).saturating_mul(size_of::<S>() as u64))
                .saturating_add(
                    (v.evidence.len() as u64).saturating_mul(size_of::<Arc<str>>() as u64),
                );
        }
        for v in &self.gates {
            count = count
                .saturating_add(
                    (v.classes.as_ref().map_or(0, |v| v.len()) as u64)
                        .saturating_mul(size_of::<C>() as u64),
                )
                .saturating_add(
                    (v.evidence.len() as u64).saturating_mul(size_of::<Arc<str>>() as u64),
                );
        }
        count
    }
}
