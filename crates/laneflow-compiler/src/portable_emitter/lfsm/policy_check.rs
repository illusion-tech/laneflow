//! 从同次受检 source view 独立核对最终位置；不调用 emitter 的位置编码/成员配对。

use super::super::budget::{Accounting, granted, with_check_ledger};
use super::super::lfsd::base::{checked_stable_id_with, checked_u32_with};
use super::*;
use crate::ledger::{BoundedVec, PassBudget, Plan};
use crate::{PolicySourceTarget, SourceLocationView, ValidatedSourceMapInput};
use laneflow_format::RegistryCheckedTableView;

mod station;
#[cfg(test)]
mod tests;

const MISMATCH: PortableEmissionError = PortableEmissionError::PolicySourceMismatch;
type Row<'a> = RegistryCheckedRowView<'a>;

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct LocationKey<'a> {
    kind: u8,
    module: u32,
    document: u32,
    text: Option<(u32, u32, u32, u32)>,
    subject: Option<u8>,
    namespace: Option<&'a str>,
    entity: Option<u16>,
    parents: [Option<&'a str>; 3],
    key: Option<&'a str>,
    owner: Option<u8>,
    relation: Option<u8>,
    occurrence: Option<u8>,
    index: Option<u32>,
    steps: [Option<(u8, u16, u16)>; 4],
    canvas: Option<&'a str>,
}

impl LocationKey<'_> {
    fn empty(kind: u8, module: u32, document: u32) -> Self {
        Self {
            kind,
            module,
            document,
            text: None,
            subject: None,
            namespace: None,
            entity: None,
            parents: [None; 3],
            key: None,
            owner: None,
            relation: None,
            occurrence: None,
            index: None,
            steps: [None; 4],
            canvas: None,
        }
    }
}

fn text(row: Row<'_>, tag: u16) -> Result<&str, PortableEmissionError> {
    match row.field_by_tag(tag).ok_or(MISMATCH)?.value()? {
        RegistryCheckedFieldValue::Utf8(v) => Ok(v),
        _ => Err(MISMATCH),
    }
}
fn number(row: Row<'_>, tag: u16) -> Result<u64, PortableEmissionError> {
    match row.field_by_tag(tag).ok_or(MISMATCH)?.value()? {
        RegistryCheckedFieldValue::U8(v) => Ok(v.into()),
        RegistryCheckedFieldValue::U16(v) => Ok(v.into()),
        RegistryCheckedFieldValue::U32(v) => Ok(v.into()),
        RegistryCheckedFieldValue::U64(v) => Ok(v),
        _ => Err(MISMATCH),
    }
}
fn raw_key(row: Row<'_>) -> Result<LocationKey<'_>, PortableEmissionError> {
    let mut key = LocationKey::empty(
        number(row, 2)? as u8,
        number(row, 3)? as u32,
        number(row, 4)? as u32,
    );
    if key.kind == 0 {
        key.text = Some((
            number(row, 5)? as u32,
            number(row, 6)? as u32,
            number(row, 7)? as u32,
            number(row, 8)? as u32,
        ));
    } else {
        key.subject = Some(number(row, 9)? as u8);
        key.namespace = row.field_by_tag(10).map(|_| text(row, 10)).transpose()?;
        key.entity = row
            .field_by_tag(11)
            .map(|_| number(row, 11).map(|v| v as u16))
            .transpose()?;
        for (i, slot) in key.parents.iter_mut().enumerate() {
            *slot = row
                .field_by_tag(12 + i as u16)
                .map(|_| text(row, 12 + i as u16))
                .transpose()?;
        }
        key.key = row.field_by_tag(15).map(|_| text(row, 15)).transpose()?;
        key.owner = row
            .field_by_tag(16)
            .map(|_| number(row, 16).map(|v| v as u8))
            .transpose()?;
        key.relation = row
            .field_by_tag(17)
            .map(|_| number(row, 17).map(|v| v as u8))
            .transpose()?;
        key.occurrence = row
            .field_by_tag(18)
            .map(|_| number(row, 18).map(|v| v as u8))
            .transpose()?;
        key.index = row
            .field_by_tag(19)
            .map(|_| number(row, 19).map(|v| v as u32))
            .transpose()?;
        if let Some(field) = row.field_by_tag(20) {
            let RegistryCheckedFieldValue::RecordVector(steps) = field.value()? else {
                return Err(MISMATCH);
            };
            for (i, step) in steps.rows().enumerate() {
                *key.steps.get_mut(i).ok_or(MISMATCH)? = Some((
                    number(step, 1)? as u8,
                    number(step, 2)? as u16,
                    number(step, 3)? as u16,
                ));
            }
        }
        key.canvas = row.field_by_tag(21).map(|_| text(row, 21)).transpose()?;
    }
    Ok(key)
}

fn source_key<'a>(
    view: SourceLocationView<'a>,
    documents: &Documents<'_>,
) -> Result<LocationKey<'a>, PortableEmissionError> {
    let (module, document) = documents.resolve(view.source_document_key())?;
    let mut key = LocationKey::empty(0, module, document);
    match view {
        SourceLocationView::Text { start, end, .. } => {
            key.text = Some((start.line(), start.column(), end.line(), end.column()));
        }
        SourceLocationView::RoadEditing(location) => {
            if location.byte_range().is_some() {
                return Err(MISMATCH);
            }
            key.kind = 1;
            let context = location.context();
            let address = match location.subject() {
                crate::RoadEditingSubject::ModuleHeader => {
                    key.subject = Some(0);
                    None
                }
                crate::RoadEditingSubject::RoadAlignment { address } => {
                    key.subject = Some(1);
                    Some(address)
                }
                crate::RoadEditingSubject::Declaration { address } => {
                    key.subject = Some(2);
                    Some(address)
                }
                crate::RoadEditingSubject::OwnerLocal {
                    owner,
                    relation,
                    occurrence,
                } => {
                    key.subject = Some(3);
                    key.relation = Some(road_editing_relation_code(*relation));
                    let (kind, index) = match *occurrence {
                        crate::RoadEditingRelationOccurrence::OrderedProductOrdinal(i) => (0, i),
                        crate::RoadEditingRelationOccurrence::CanonicalSetOrdinal(i) => (1, i),
                    };
                    key.occurrence = Some(kind);
                    key.index = Some(index);
                    match owner {
                        crate::RoadEditingOwner::ModuleHeader => {
                            key.owner = Some(0);
                            None
                        }
                        crate::RoadEditingOwner::Address(a) => {
                            key.owner = Some(1);
                            Some(a)
                        }
                    }
                }
                crate::RoadEditingSubject::Wire { .. } => return Err(MISMATCH),
            };
            if let Some(address) = address {
                key.namespace = Some(address.module_namespace(context));
                key.entity = address.entity_kind().map(EntityKind::code);
                key.key = Some(address.local_key(context));
                for (i, parent) in address.owner_local_keys(context).enumerate() {
                    *key.parents.get_mut(i).ok_or(MISMATCH)? = Some(parent);
                }
            }
            if let Some(path) = location.property_path() {
                for (i, step) in path.steps().iter().enumerate() {
                    *key.steps.get_mut(i).ok_or(MISMATCH)? = Some(match *step {
                        crate::RoadEditingPropertyStep::TableField { table, field_id } => {
                            (0, road_editing_table_code(table), field_id)
                        }
                        crate::RoadEditingPropertyStep::StructMember {
                            structure,
                            member_id,
                        } => (1, road_editing_struct_code(structure), u16::from(member_id)),
                        crate::RoadEditingPropertyStep::UnionVariant {
                            union,
                            discriminant,
                        } => (2, road_editing_union_code(union), u16::from(discriminant)),
                    });
                }
            }
            key.canvas = location.canvas_selection();
        }
    }
    Ok(key)
}

fn ordinals(
    row: Row<'_>,
    tag: u16,
) -> Result<RegistryCheckedOrdinalVectorView<'_>, PortableEmissionError> {
    match row.field_by_tag(tag).ok_or(MISMATCH)?.value()? {
        RegistryCheckedFieldValue::OrdinalVectorU32(v) => Ok(v),
        _ => Err(MISMATCH),
    }
}

#[derive(Clone, Copy)]
struct Member<'a> {
    owner: [u8; 16],
    kind: u8,
    key: &'a str,
    local_index: u32,
    row: Row<'a>,
}

/// 独立检查 LFSM 7 的完整策略来源和 Movement 方向来源。
///
/// source 必须来自同次 CompilationOutput。以实际 LFCA/文档描述符重建全集，不接受
/// LFSM 自报地址作为来源正本；既有角色的来源语义仍由原有编译流水线拥有。
///
/// # Errors
///
/// LFSM 策略来源与实际 LFCA/文档描述符重建的全集不一致（mismatch）、LFCA 或
/// LFSM 字节格式预检失败（`Format`）、受控存储分配失败（`AllocationFailure`）
/// 或宿主存续预算超限（`CompileLimitExceeded`）时返回相应
/// [`PortableEmissionError`]；超大 LFCA 的实体表聚合行数超出 `u32` 时返回
/// `ArithmeticOverflow`。
pub fn check_portable_policy_sources(
    artifact: &[u8],
    source: &ValidatedSourceMapInput,
    map: &[u8],
    limits: FormatLimits,
    policy: crate::CanonicalConsumerPolicy<'_>,
) -> Result<(), PortableEmissionError> {
    with_check_ledger(policy.operation_budget(), |accounting| {
        let canonical =
            preflight_object_values(artifact, PortableObjectKind::CanonicalArtifact, limits)?;
        check_policy_sources(
            accounting,
            canonical,
            source,
            map,
            limits,
            policy.capacity(),
        )
    })
}

/// [`check_portable_policy_sources`] 的内部实现；发射以发射账本直接调用。
pub(in crate::portable_emitter) fn check_policy_sources(
    accounting: Accounting<'_>,
    canonical: ValueCheckedObjectView<'_>,
    source: &ValidatedSourceMapInput,
    map: &[u8],
    limits: FormatLimits,
    capacity: &laneflow_static_contract::CanonicalNetworkCapacity,
) -> Result<(), PortableEmissionError> {
    let artifact = canonical.bytes();
    super::super::admission::admit_canonical_view(
        canonical.registry_view(),
        capacity,
        super::super::CanonicalInputSide::Target,
        MISMATCH,
    )?;
    let revision = canonical.checked_network_revision().map_err(|_| MISMATCH)?;
    let view = preflight_object_values(map, PortableObjectKind::SourceMap, limits)?.registry_view();
    let bindings = table(view, 0, 0)?.row(0).ok_or(MISMATCH)?;
    if bindings.field_by_tag(4).ok_or(MISMATCH)?.value_bytes() != sha256(artifact).as_bytes()
        || number(bindings, 5)? != artifact.len() as u64
        || bindings.field_by_tag(2).ok_or(MISMATCH)?.value_bytes()
            != revision.into_digest().as_bytes()
        || bindings.field_by_tag(8).ok_or(MISMATCH)?.value_bytes()
            != source_collection_digest_from_map(source)?
    {
        return Err(MISMATCH);
    }
    let provenance = table(canonical.registry_view(), 6, 0)?
        .row(0)
        .ok_or(MISMATCH)?;
    // compiler ID 和来源摘要必须同时属于这份 LFCA，不能仅把 LFSM 重新绑定到别的修订。
    if provenance.field_by_tag(1).ok_or(MISMATCH)?.value_bytes()
        != bindings.field_by_tag(6).ok_or(MISMATCH)?.value_bytes()
        || provenance.field_by_tag(3).ok_or(MISMATCH)?.value_bytes()
            != bindings.field_by_tag(8).ok_or(MISMATCH)?.value_bytes()
    {
        return Err(MISMATCH);
    }
    let root = canonical.registry_view();
    let member_count = (1..=4).try_fold(0_usize, |n, t| {
        n.checked_add(table(root, 3, t)?.row_count() as usize)
            .ok_or(PortableEmissionError::ArithmeticOverflow)
    })?;
    let needs_projection = !source.station_sources.is_empty()
        || source.policy_sources().len() != 0
        || table(root, 2, 22)?.row_count() != 0
        || member_count != 0
        || table(root, 2, 5)?
            .rows()
            .any(|r| r.field_by_tag(7).is_some());
    let pass = accounting.admit(
        "policy-source-check",
        policy_source_plan(source, view, root, member_count, needs_projection)?,
    )?;
    check_source_projection(&pass, source, view, root, member_count, needs_projection)?;
    pass.finish(0)?;
    Ok(())
}

/// 本检查的计划峰值。文档表、位置键与语言码贯穿全程；模块主来源、位置引用位图与
/// 策略投影三个子阶段先后进行，取峰值。空策略路网不建立位置键副本与策略投影。
fn policy_source_plan(
    source: &ValidatedSourceMapInput,
    view: RegistryCheckedObjectView<'_>,
    root: RegistryCheckedObjectView<'_>,
    member_count: usize,
    needs_projection: bool,
) -> Result<Plan, PortableEmissionError> {
    let documents = source.source_documents().len();
    let modules = source.source_modules().len();
    let location_rows = table(view, 1, 2)?.row_count() as usize;
    let mut plan = Plan::ZERO
        .array::<(&str, u32)>(documents)
        .array::<u32>(documents)
        .array::<LocationKey<'_>>(if needs_projection { location_rows } else { 0 })
        .array::<u8>(modules);
    let primaries = Plan::ZERO.array::<(u32, crate::SourceModuleSourceView<'_>)>(modules);
    let used = Plan::ZERO.array::<bool>(location_rows);
    let mut phases = primaries.max(used).max(station::plan(source, root)?);
    if needs_projection {
        let contributing = source
            .policy_sources()
            .map(|s| s.contributing_sources().len())
            .max()
            .unwrap_or(0);
        let projection = Plan::ZERO
            .array::<[u8; 16]>(table(root, 2, 22)?.row_count() as usize)
            .array::<Member<'_>>(member_count)
            .array::<crate::PolicySourceView<'_>>(source.policy_sources().len())
            .array::<Row<'_>>(table(view, 2, 0)?.row_count() as usize)
            .array::<Row<'_>>(table(view, 3, 0)?.row_count() as usize)
            .array::<u32>(contributing)
            .array::<([u8; 16], crate::MovementSourceView<'_>)>(source.movement_sources().len());
        phases = phases.max(projection);
    }
    plan = plan.plus(phases);
    Ok(plan)
}

fn check_source_projection(
    pass: &PassBudget<'_>,
    source: &ValidatedSourceMapInput,
    view: RegistryCheckedObjectView<'_>,
    root: RegistryCheckedObjectView<'_>,
    member_count: usize,
    needs_projection: bool,
) -> Result<(), PortableEmissionError> {
    let documents = check_documents(source, view, pass)?;
    let location_table = table(view, 1, 2)?;
    // 空策略路网只做流式位置扫描和引用位图；不为没有策略的常规输入建立完整位置键副本。
    let mut locations = granted::<LocationKey<'_>>(
        if needs_projection {
            location_table.row_count() as usize
        } else {
            0
        },
        pass,
    )?;
    let mut languages = granted::<u8>(source.source_modules().len(), pass)?;
    languages.try_extend(
        source
            .source_modules()
            .map(|m| (source_language_code(m.source_language()) - 1) as u8),
    )?;
    // 只保存来源借用及 LFSM ordinal；按实际 ordinal 合并位置流，不随机重扫位置表。
    let mut primaries =
        granted::<(u32, crate::SourceModuleSourceView<'_>)>(source.source_modules().len(), pass)?;
    for (row, module) in table(view, 1, 0)?
        .rows()
        .zip(source.source_module_sources())
    {
        primaries.push((checked_u32_with(row, 13, MISMATCH)?, module))?;
    }
    primaries.sort_unstable_by_key(|p| p.0);
    let mut primary_index = 0;
    let mut previous_location = None;
    for (i, row) in location_table.rows().enumerate() {
        if number(row, 1)? != i as u64 {
            return Err(MISMATCH);
        }
        let key = raw_key(row)?;
        if previous_location.is_some_and(|last| last >= key)
            || documents
                .entries
                .get(key.document as usize)
                .is_none_or(|d| d.1 != key.module)
            || languages.get(key.module as usize) != Some(&key.kind)
        {
            return Err(MISMATCH);
        }
        while let Some((ordinal, module)) = primaries.get(primary_index)
            && *ordinal as usize == i
        {
            if key != source_key(module.primary_source(), &documents)? {
                return Err(MISMATCH);
            }
            primary_index += 1;
        }
        previous_location = Some(key);
        if needs_projection {
            locations.push(key)?;
        }
    }
    if primary_index != primaries.len() {
        return Err(MISMATCH);
    }
    drop(primaries);
    let projection_rows = check_pool(view, location_table.row_count() as usize, pass)?;
    if projection_rows.policies != table(root, 2, 22)?.row_count() as usize
        || projection_rows.members != member_count
        || projection_rows.movements != table(root, 2, 5)?.row_count() as usize
    {
        return Err(MISMATCH);
    }
    station::check(source, root, view, &locations, &documents, pass)?;
    if !needs_projection {
        if projection_rows.movement_contributions {
            return Err(MISMATCH);
        }
        return Ok(());
    }
    let policies = table(root, 2, 22)?;
    let owners = policy_owner_ids(policies, pass)?;
    let mut members = granted::<Member<'_>>(member_count, pass)?;
    for kind in 0..4_u8 {
        let mut previous_owner = None;
        let mut local_index = 0;
        for row in table(root, 3, u32::from(kind) + 1)?.rows() {
            let ordinal = checked_u32_with(row, 1, MISMATCH)?;
            if previous_owner != Some(ordinal) {
                previous_owner = Some(ordinal);
                local_index = 0;
            }
            members.push(Member {
                owner: *owners.get(ordinal as usize).ok_or(MISMATCH)?,
                kind,
                key: text(row, 2)?,
                local_index,
                row,
            })?;
            local_index += 1;
        }
    }
    drop(owners);
    members.sort_unstable_by_key(|m| (m.owner, m.kind, m.key));
    let mut sources = granted::<crate::PolicySourceView<'_>>(source.policy_sources().len(), pass)?;
    sources.try_extend(source.policy_sources())?;
    sources.sort_unstable_by(|a, b| a.target().cmp(b.target()));
    if sources.windows(2).any(|w| w[0].target() == w[1].target()) {
        return Err(MISMATCH);
    }
    let mut stable_rows = granted::<Row<'_>>(table(view, 2, 0)?.row_count() as usize, pass)?;
    stable_rows.try_extend(table(view, 2, 0)?.rows())?;
    let mut local_rows = granted::<Row<'_>>(table(view, 3, 0)?.row_count() as usize, pass)?;
    local_rows.try_extend(table(view, 3, 0)?.rows())?;
    let mut seen = 0_usize;
    let mut identities = policy_identities(root)?;
    for row in policies.rows() {
        let id = checked_stable_id_with(row, 2, MISMATCH)?;
        let ordinal = checked_u32_with(row, 1, MISMATCH)?;
        let identity = identities.next().ok_or(MISMATCH)?;
        if number(identity, 1)? != 24
            || checked_u32_with(identity, 2, MISMATCH)? != ordinal
            || checked_stable_id_with(identity, 3, MISMATCH)? != id
        {
            return Err(MISMATCH);
        }
        let target = PolicySourceTarget::Declaration {
            id: typed_id(id),
            ordinal: Ordinal::from_raw(ordinal),
        };
        let source_view = find_source(&sources, &target)?;
        let actual = find_stable(&stable_rows, 24, id)?;
        if number(actual, 3)? != u64::from(ordinal) {
            return Err(MISMATCH);
        }
        check_projection(source_view, actual, 4, &locations, &documents, pass)?;
        let primary = source_key(source_view.primary_source(), &documents)?;
        check_policy_primary(primary, identity, source)?;
        check_road_fields(source_view, primary, row, None, &documents)?;
        seen += 1;
    }
    if identities.next().is_some() {
        return Err(MISMATCH);
    }
    for member in &members {
        // 比较借用 key，不从 LFSM localIndex 反推需要检查的来源成员。
        let source_view = sources
            .binary_search_by(|s| match s.target() {
                PolicySourceTarget::Declaration { .. } => core::cmp::Ordering::Less,
                PolicySourceTarget::Member { owner, kind, key } => (
                    stable_id_bytes(*owner),
                    kind.code(),
                    key.as_ref(),
                )
                    .cmp(&(member.owner, member.kind, member.key)),
                PolicySourceTarget::MovementDirection { .. } => core::cmp::Ordering::Greater,
            })
            .map(|i| sources[i])
            .map_err(|_| MISMATCH)?;
        let actual = find_local(
            &local_rows,
            member.owner,
            member.kind + 33,
            member.local_index,
        )?;
        check_projection(source_view, actual, 5, &locations, &documents, pass)?;
        let primary = source_key(source_view.primary_source(), &documents)?;
        let owner = find_source(
            &sources,
            &PolicySourceTarget::Declaration {
                id: typed_id(member.owner),
                ordinal: Ordinal::from_raw(checked_u32_with(member.row, 1, MISMATCH)?),
            },
        )?;
        let owner_primary = source_key(owner.primary_source(), &documents)?;
        if primary.module != owner_primary.module {
            return Err(MISMATCH);
        }
        if primary.kind == 1 {
            let mut expected = owner_primary;
            expected.subject = Some(3);
            expected.owner = Some(1);
            expected.relation = Some(member.kind + 16);
            expected.occurrence = Some(1);
            expected.index = Some(member.local_index);
            expected.steps = [Some((0, 40, u16::from(member.kind) + 2)), None, None, None];
            if primary != expected {
                return Err(MISMATCH);
            }
        }
        check_road_fields(
            source_view,
            primary,
            member.row,
            Some(member.kind),
            &documents,
        )?;
        seen += 1;
    }
    let mut movement_sources = granted::<([u8; 16], crate::MovementSourceView<'_>)>(
        source.movement_sources().len(),
        pass,
    )?;
    movement_sources.try_extend(
        source
            .movement_sources()
            .map(|s| (stable_id_bytes(s.stable_id()), s)),
    )?;
    movement_sources.sort_unstable_by_key(|s| s.0);
    for row in table(root, 2, 5)?.rows() {
        let id = checked_stable_id_with(row, 2, MISMATCH)?;
        let actual = find_stable(&stable_rows, EntityKind::Movement.code(), id)?;
        if number(actual, 3)? != number(row, 1)? {
            return Err(MISMATCH);
        }
        let movement_source = movement_sources
            .binary_search_by_key(&id, |s| s.0)
            .map(|i| movement_sources[i].1)
            .map_err(|_| MISMATCH)?;
        let movement_primary = source_key(movement_source.primary_source(), &documents)?;
        if locations.get(number(actual, 4)? as usize) != Some(&movement_primary) {
            return Err(MISMATCH);
        }
        if row.field_by_tag(7).is_some() {
            let direction = find_source(
                &sources,
                &PolicySourceTarget::MovementDirection { id: typed_id(id) },
            )?;
            let expected = source_key(direction.primary_source(), &documents)?;
            if expected.module != movement_primary.module {
                return Err(MISMATCH);
            }
            let ordinal = locations.binary_search(&expected).map_err(|_| MISMATCH)? as u32;
            let contributing = ordinals(actual, 5)?;
            if contributing.len() != 1
                || contributing.get(0) != Some(ordinal)
                || direction.contributing_sources().len() != 0
            {
                return Err(MISMATCH);
            }
            if expected.kind == 1 {
                let mut primary = expected;
                primary.steps = [None; 4];
                if primary != movement_primary {
                    return Err(MISMATCH);
                }
                if expected.steps != [Some((0, 14, 5)), None, None, None] {
                    return Err(MISMATCH);
                }
                if locations.get(number(actual, 4)? as usize) != Some(&primary) {
                    return Err(MISMATCH);
                }
            }
            seen += 1;
        } else if !ordinals(actual, 5)?.is_empty() {
            return Err(MISMATCH);
        }
    }
    if seen != sources.len() {
        return Err(MISMATCH);
    }
    Ok(())
}

fn table(
    view: RegistryCheckedObjectView<'_>,
    section: u32,
    table: u32,
) -> Result<laneflow_format::RegistryCheckedTableView<'_>, PortableEmissionError> {
    view.section(section)
        .and_then(|s| s.table(table))
        .ok_or(MISMATCH)
}

fn typed_id<K: EntityKindMarker>(bytes: [u8; 16]) -> StableId<K> {
    StableId::from_untyped(laneflow_static_contract::StableId128::from_bytes(bytes))
}

fn find_source<'a>(
    sources: &[crate::PolicySourceView<'a>],
    target: &PolicySourceTarget,
) -> Result<crate::PolicySourceView<'a>, PortableEmissionError> {
    sources
        .binary_search_by(|s| s.target().cmp(target))
        .map(|i| sources[i])
        .map_err(|_| MISMATCH)
}
fn find_stable<'a>(
    rows: &[Row<'a>],
    kind: u16,
    id: [u8; 16],
) -> Result<Row<'a>, PortableEmissionError> {
    rows.binary_search_by_key(&(kind, id), |r| {
        (
            number(*r, 1).unwrap_or(0) as u16,
            checked_stable_id_with(*r, 2, MISMATCH).unwrap_or_default(),
        )
    })
    .map(|i| rows[i])
    .map_err(|_| MISMATCH)
}
fn find_local<'a>(
    rows: &[Row<'a>],
    id: [u8; 16],
    role: u8,
    index: u32,
) -> Result<Row<'a>, PortableEmissionError> {
    rows.binary_search_by_key(&(24_u16, id, role, index), |r| {
        (
            number(*r, 1).unwrap_or(0) as u16,
            checked_stable_id_with(*r, 2, MISMATCH).unwrap_or_default(),
            number(*r, 3).unwrap_or(0) as u8,
            number(*r, 4).unwrap_or(0) as u32,
        )
    })
    .map(|i| rows[i])
    .map_err(|_| MISMATCH)
}

fn policy_owner_ids(
    policies: RegistryCheckedTableView<'_>,
    pass: &PassBudget<'_>,
) -> Result<BoundedVec<[u8; 16]>, PortableEmissionError> {
    // 只索引成员需要的 StableId；共用累计预算，不复制策略或 Identity 载荷。
    let mut owners = granted::<[u8; 16]>(policies.row_count() as usize, pass)?;
    for (ordinal, row) in policies.rows().enumerate() {
        if checked_u32_with(row, 1, MISMATCH)? as usize != ordinal {
            return Err(MISMATCH);
        }
        owners.push(checked_stable_id_with(row, 2, MISMATCH)?)?;
    }
    Ok(owners)
}

fn policy_identities(
    view: RegistryCheckedObjectView<'_>,
) -> Result<impl Iterator<Item = Row<'_>>, PortableEmissionError> {
    let offset = (0..22).try_fold(0_u32, |n, i| {
        n.checked_add(table(view, 2, i)?.row_count())
            .ok_or(PortableEmissionError::ArithmeticOverflow)
    })?;
    let identities = table(view, 1, 0)?;
    let expected = offset
        .checked_add(table(view, 2, 22)?.row_count())
        .ok_or(PortableEmissionError::ArithmeticOverflow)?;
    if identities.row_count() != expected {
        return Err(MISMATCH);
    }
    // 仅跳过一次前序种类；之后逐行与策略配对，跨 chunk 保持同一个游标。
    Ok(identities.rows().skip(offset as usize))
}

fn check_policy_primary(
    key: LocationKey<'_>,
    identity: Row<'_>,
    source: &ValidatedSourceMapInput,
) -> Result<(), PortableEmissionError> {
    let RegistryCheckedFieldValue::RecordVector(fields) =
        identity.field_by_tag(4).ok_or(MISMATCH)?.value()?
    else {
        return Err(MISMATCH);
    };
    let kind = number(identity, 1)? as u16;
    let mut namespace = None;
    let mut local = None;
    let mut parents = [None; 3];
    // Identity 的字段顺序就是 namespace、祖先 key、local key；此处读取真实原像。
    let field_count = fields.len() as usize;
    for (i, field) in fields.rows().enumerate() {
        let value = core::str::from_utf8(field.field_by_tag(2).ok_or(MISMATCH)?.value_bytes())
            .map_err(|_| MISMATCH)?;
        if i == 0 {
            namespace = Some(value);
        } else if i + 1 == field_count {
            local = Some(value);
        } else {
            *parents.get_mut(i - 1).ok_or(MISMATCH)? = Some(value);
        }
    }
    let module = source
        .source_modules()
        .nth(key.module as usize)
        .ok_or(MISMATCH)?;
    if Some(module.authoring_namespace_id()) != namespace || kind != 24 {
        return Err(MISMATCH);
    }
    if key.kind == 0 {
        return Ok(());
    }
    if key.namespace != namespace
        || key.entity != Some(kind)
        || key.key != local
        || key.parents != parents
        || key.subject != Some(2)
        || key.owner.is_some()
        || key.relation.is_some()
        || key.occurrence.is_some()
        || key.index.is_some()
        || key.steps != [None; 4]
    {
        return Err(MISMATCH);
    }
    Ok(())
}

fn check_projection(
    source: crate::PolicySourceView<'_>,
    row: Row<'_>,
    primary_tag: u16,
    locations: &[LocationKey<'_>],
    documents: &Documents<'_>,
    pass: &PassBudget<'_>,
) -> Result<(), PortableEmissionError> {
    let primary = source_key(source.primary_source(), documents)?;
    if locations.get(number(row, primary_tag)? as usize) != Some(&primary) {
        return Err(MISMATCH);
    }
    let mut expected = granted::<u32>(source.contributing_sources().len(), pass)?;
    for view in source.contributing_sources() {
        let key = source_key(view, documents)?;
        expected.push(locations.binary_search(&key).map_err(|_| MISMATCH)? as u32)?;
    }
    expected.sort_unstable();
    expected.dedup();
    let actual = ordinals(row, primary_tag + 1)?;
    if actual.len() as usize != expected.len()
        || expected
            .iter()
            .enumerate()
            .any(|(i, v)| actual.get(i as u32) != Some(*v))
    {
        return Err(MISMATCH);
    }
    Ok(())
}

fn check_road_fields(
    source: crate::PolicySourceView<'_>,
    primary: LocationKey<'_>,
    row: Row<'_>,
    kind: Option<u8>,
    documents: &Documents<'_>,
) -> Result<(), PortableEmissionError> {
    if primary.kind == 0 {
        return Ok(());
    }
    // 门规则最多 8 个贡献字段：key、gate、classes、两个枚举、evidence 与两组相位。
    let mut expected = [None; 8];
    let count = if let Some(kind) = kind {
        let mut count = 0;
        // key 是来源 field 0；LFCA owner 不在成员贡献集合，tag 2.. 恰映射 field 0..。
        for field in row.fields().filter(|f| f.tag() >= 2) {
            expected[count] = Some([
                Some((0, 40, u16::from(kind) + 2)),
                Some((0, u16::from(kind) + 41, field.tag() - 2)),
                None,
                None,
            ]);
            count += 1;
        }
        count
    } else {
        expected[0] = Some([Some((0, 40, 0)), None, None, None]);
        expected[1] = Some([Some((0, 40, 1)), Some((0, 30, 0)), None, None]);
        expected[2] = Some([Some((0, 40, 1)), Some((0, 30, 1)), None, None]);
        if row.field_by_tag(5).is_some() {
            expected[3] = Some([Some((0, 40, 1)), Some((0, 30, 2)), None, None]);
            4
        } else {
            3
        }
    };
    let mut seen = [false; 8];
    for view in source.contributing_sources() {
        let field = source_key(view, documents)?;
        let index = expected[..count]
            .iter()
            .position(|steps| *steps == Some(field.steps))
            .ok_or(MISMATCH)?;
        let mut address = field;
        address.steps = primary.steps;
        if address != primary {
            return Err(MISMATCH);
        }
        seen[index] = true;
    }
    if seen[..count].iter().any(|v| !v) {
        return Err(MISMATCH);
    }
    Ok(())
}

struct Documents<'a> {
    // entries 保持真实全局 ordinal，by_key 只保存排序索引，不重排或复制文档键。
    entries: BoundedVec<(&'a str, u32)>,
    by_key: BoundedVec<u32>,
}

impl Documents<'_> {
    fn resolve(&self, key: &str) -> Result<(u32, u32), PortableEmissionError> {
        let index = self
            .by_key
            .binary_search_by_key(&key, |i| self.entries[*i as usize].0)
            .map_err(|_| MISMATCH)?;
        let document = self.by_key[index];
        Ok((self.entries[document as usize].1, document))
    }
}

fn check_documents<'a>(
    source: &'a ValidatedSourceMapInput,
    view: RegistryCheckedObjectView<'_>,
    pass: &PassBudget<'_>,
) -> Result<Documents<'a>, PortableEmissionError> {
    let module_table = table(view, 1, 0)?;
    if module_table.row_count() as usize != source.source_modules().len() {
        return Err(MISMATCH);
    }
    for (i, (module, row)) in source.source_modules().zip(module_table.rows()).enumerate() {
        if number(row, 1)? != i as u64
            || text(row, 2)? != module.authoring_namespace_id()
            || number(row, 3)? != u64::from(source_language_code(module.source_language()))
            || row.field_by_tag(4).ok_or(MISMATCH)?.value_bytes()
                != module.source_document_set_digest()
            || number(row, 5)? != u64::from(module.source_document_set_digest_version())
            || number(row, 6)? != u64::from(module.frontend_version())
            || row.field_by_tag(7).ok_or(MISMATCH)?.value_bytes()
                != module.frontend_options_digest()
            || text(row, 8)? != module.generator_build_id()
            || row.field_by_tag(9).ok_or(MISMATCH)?.value_bytes()
                != module.parameters_and_inputs_digest()
            || row.field_by_tag(10).map(|_| number(row, 10)).transpose()? != module.random_seed()
            || text(row, 11)? != module.provenance()
        {
            return Err(MISMATCH);
        }
        let RegistryCheckedFieldValue::RecordVector(imports) =
            row.field_by_tag(12).ok_or(MISMATCH)?.value()?
        else {
            return Err(MISMATCH);
        };
        if imports.len() as usize != module.imports().len() {
            return Err(MISMATCH);
        }
        for (actual, expected) in imports.rows().zip(module.imports()) {
            if text(actual, 1)? != expected {
                return Err(MISMATCH);
            }
        }
    }
    let mut documents = granted::<(&str, u32)>(source.source_documents().len(), pass)?;
    let table = table(view, 1, 1)?;
    if table.row_count() as usize != source.source_documents().len() {
        return Err(MISMATCH);
    }
    // 受检输入的文档按模块拓扑顺序连续登记；每个模块最多消费一次。
    let mut modules = source.source_modules().enumerate().peekable();
    for (i, (doc, row)) in source.source_documents().zip(table.rows()).enumerate() {
        while modules
            .peek()
            .is_some_and(|(_, m)| m.authoring_namespace_id() != doc.authoring_namespace_id())
        {
            modules.next();
        }
        let module = modules.peek().ok_or(MISMATCH)?.0 as u32;
        if number(row, 1)? != i as u64
            || number(row, 2)? != u64::from(module)
            || text(row, 3)? != doc.source_document_key()
            || row.field_by_tag(4).ok_or(MISMATCH)?.value_bytes() != doc.source_document_digest()
            || number(row, 5)? != u64::from(doc.source_record_byte_len())
            || row.field_by_tag(6).map(|_| text(row, 6)).transpose()?
                != doc.origin().display_source()
        {
            return Err(MISMATCH);
        }
        documents.push((doc.source_document_key(), module))?;
    }
    let mut by_key = granted::<u32>(documents.len(), pass)?;
    by_key.try_extend(0..u32::try_from(documents.len()).map_err(|_| MISMATCH)?)?;
    by_key.sort_unstable_by_key(|i| documents[*i as usize].0);
    if by_key
        .windows(2)
        .any(|w| documents[w[0] as usize].0 == documents[w[1] as usize].0)
    {
        return Err(MISMATCH);
    }
    Ok(Documents {
        entries: documents,
        by_key,
    })
}

#[derive(Default)]
struct ProjectionRowCounts {
    policies: usize,
    members: usize,
    movements: usize,
    movement_contributions: bool,
}

fn check_pool(
    view: RegistryCheckedObjectView<'_>,
    location_count: usize,
    pass: &PassBudget<'_>,
) -> Result<ProjectionRowCounts, PortableEmissionError> {
    let mut used = granted::<bool>(location_count, pass)?;
    used.resize(location_count, false)?;
    let mut counts = ProjectionRowCounts::default();
    let mut previous_stable = None;
    for (section, table_id, scalar, vector) in [
        (1, 0, Some(13), None),
        (2, 0, Some(4), Some(5)),
        (3, 0, Some(5), Some(6)),
        (3, 1, Some(8), None),
        (4, 0, None, Some(7)),
    ] {
        for row in table(view, section, table_id)?.rows() {
            // 与位置引用复用一次扫描；全局键跨 chunk 连续，保证后续二分的有序与唯一性。
            let movement = match (section, table_id) {
                (2, 0) => {
                    let kind = number(row, 1)?;
                    let key = (kind, checked_stable_id_with(row, 2, MISMATCH)?);
                    if previous_stable.is_some_and(|previous| previous >= key) {
                        return Err(MISMATCH);
                    }
                    previous_stable = Some(key);
                    counts.policies += usize::from(kind == 24);
                    counts.movements += usize::from(kind == 6);
                    kind == 6
                }
                (3, 0) => {
                    counts.members += usize::from(number(row, 1)? == 24);
                    false
                }
                _ => false,
            };
            if let Some(tag) = scalar {
                *used.get_mut(number(row, tag)? as usize).ok_or(MISMATCH)? = true;
            }
            if let Some(tag) = vector {
                let values = ordinals(row, tag)?;
                counts.movement_contributions |= movement && !values.is_empty();
                for i in 0..values.len() {
                    *used
                        .get_mut(values.get(i).ok_or(MISMATCH)? as usize)
                        .ok_or(MISMATCH)? = true;
                }
            }
        }
    }
    if used.iter().any(|v| !v) {
        return Err(MISMATCH);
    }
    Ok(counts)
}
