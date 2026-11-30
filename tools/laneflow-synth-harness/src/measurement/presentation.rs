use bevy_ecs::{entity::Entity, resource::Resource, world::World};
use bevy_math::Vec3;
use bevy_transform::components::Transform;
use laneflow_bevy::{LaneFlowCommittedPoseBatch, LaneFlowSession};
use laneflow_runtime::{PoseSource, VehicleHandle};
use laneflow_spatial::FramePlacementToken;
use laneflow_static_contract::CanonicalFrameOrdinal;
use serde_json::{Value, json};

use crate::{Error, failure, require};

use super::driver::Driver;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ApplyReport {
    pub sourced: usize,
    pub applied: usize,
}

struct FrameGroup {
    frame: CanonicalFrameOrdinal,
    handles: Vec<VehicleHandle>,
    poses: LaneFlowCommittedPoseBatch,
}

#[derive(Resource)]
pub(super) struct Presentation {
    pub selected: Vec<usize>,
    groups: Vec<FrameGroup>,
    staged: Vec<(Entity, Transform)>,
    pub high_water: usize,
}

impl Presentation {
    pub fn new(selected: Vec<usize>) -> Self {
        Self {
            staged: Vec::with_capacity(selected.len()),
            selected,
            groups: Vec::new(),
            high_water: 0,
        }
    }

    pub fn apply(
        &mut self,
        ecs: &mut World,
        token: FramePlacementToken,
    ) -> Result<ApplyReport, Error> {
        for group in &mut self.groups {
            group.handles.clear();
        }
        let driver = ecs.resource::<Driver>();
        let session = ecs.resource::<LaneFlowSession>();
        for &rank in &self.selected {
            let handle = driver
                .handles
                .get(rank)
                .copied()
                .ok_or_else(|| failure("presentation selection rank", rank))?;
            let Some(frame) = committed_source_frame(session, handle)? else {
                continue;
            };
            let index = match self.groups.iter().position(|group| group.frame == frame) {
                Some(index) => index,
                None => {
                    self.groups.push(FrameGroup {
                        frame,
                        handles: Vec::new(),
                        poses: LaneFlowCommittedPoseBatch::new(),
                    });
                    self.groups.len() - 1
                }
            };
            self.groups[index].handles.push(handle);
        }
        let mut sourced = 0;
        self.staged.clear();
        for index in 0..self.groups.len() {
            if self.groups[index].handles.is_empty() {
                continue;
            }
            {
                let group = &mut self.groups[index];
                let mut session = ecs.resource_mut::<LaneFlowSession>();
                let context = session.consumption_context();
                session
                    .extract_selected_committed_pose_batch(
                        context,
                        &group.handles,
                        token,
                        &mut group.poses,
                    )
                    .map_err(|e| failure("selected pose extraction", e))?;
                sourced += group.poses.vehicles().len();
            }
            let group = &self.groups[index];
            Self::stage(&mut self.staged, ecs, token, group.frame, &group.poses)?;
        }
        // 独占 ECS 借用期间，预检后的 Entity/Transform 不会变化。
        for &(entity, transform) in &self.staged {
            *ecs.get_mut::<Transform>(entity)
                .expect("prevalidated Transform") = transform;
        }
        self.high_water = self.high_water.max(self.staged.len());
        Ok(ApplyReport {
            sourced,
            applied: self.staged.len(),
        })
    }

    #[cfg(test)]
    pub(super) fn contains_source(&self, handle: VehicleHandle) -> bool {
        self.groups
            .iter()
            .any(|group| !group.handles.is_empty() && group.poses.vehicles().contains(&handle))
    }

    fn stage(
        staged: &mut Vec<(Entity, Transform)>,
        ecs: &World,
        token: FramePlacementToken,
        frame: CanonicalFrameOrdinal,
        poses: &LaneFlowCommittedPoseBatch,
    ) -> Result<(), Error> {
        let session = ecs.resource::<LaneFlowSession>();
        let driver = ecs.resource::<Driver>();
        require(
            session.consumption_context_is_current(poses.context())
                && poses.tick() == session.world().tick_index()
                && poses.batch().placement_token() == token
                && poses.batch().network_revision()
                    == Some(session.world().revision().network_revision())
                && poses.batch().canonical_frame() == Some(frame)
                && poses.vehicles().len() == poses.batch().records().len(),
            || "表现批次上下文不符".into(),
        )?;
        for (index, (&handle, record)) in poses
            .vehicles()
            .iter()
            .zip(poses.batch().records())
            .enumerate()
        {
            require(record.record().raw() == index as u32, || {
                "pose record 顺序不符".into()
            })?;
            let rank = *driver
                .ranks
                .get(&handle)
                .ok_or_else(|| failure("pose handle", handle))?;
            let entity = session
                .vehicle_entity(handle)
                .ok_or_else(|| failure("pose binding", rank))?;
            require(
                driver.entities[rank] == Some(entity) && ecs.get::<Transform>(entity).is_some(),
                || "Entity/Transform 映射失效".into(),
            )?;
            let pose = record.pose();
            let p = pose.position();
            let t = pose.tangent();
            let u = pose.up();
            let transform = Transform::from_xyz(p.x(), p.y(), p.z()).looking_to(
                Vec3::new(t.x(), t.y(), t.z()),
                Vec3::new(u.x(), u.y(), u.z()),
            );
            require(
                transform.translation.is_finite()
                    && transform.rotation.is_finite()
                    && transform.scale.is_finite(),
                || "非有限 Transform".into(),
            )?;
            staged.push((entity, transform));
        }
        Ok(())
    }

    pub fn resources(&self) -> Value {
        let selected_handle_capacity = self
            .groups
            .iter()
            .map(|group| group.handles.capacity())
            .sum::<usize>();
        json!({"selected_rank_capacity":self.selected.capacity(),"selected_handle_capacity":selected_handle_capacity,
            "staged_transform_capacity":self.staged.capacity(),"presented_high_water":self.high_water,
            "host_selection_bytes":self.selected.capacity()*std::mem::size_of::<usize>()+selected_handle_capacity*std::mem::size_of::<VehicleHandle>(),
            "host_staging_bytes":self.staged.capacity()*std::mem::size_of::<(Entity,Transform)>(),
            "scope":"owned_host_buffers_only_session_and_spatial_private_capacity_unexposed"})
    }
}

fn committed_source_frame(
    session: &LaneFlowSession,
    handle: VehicleHandle,
) -> Result<Option<CanonicalFrameOrdinal>, Error> {
    let world = session.world();
    let Some(source) = world
        .committed_pose_source(handle)
        .map_err(|error| failure("pose source frame", error))?
    else {
        return Ok(None);
    };
    let edge = match source {
        PoseSource::Lane { edge, .. } => edge,
        PoseSource::Parking { space } => {
            world
                .revision()
                .traffic()
                .relations()
                .parking_space_entry(space)
                .ok_or_else(|| failure("parking pose frame", space))?
                .0
        }
    };
    world
        .revision()
        .spatial()
        .and_then(|spatial| spatial.lane_pose())
        .and_then(|network| network.lane_geometry(edge))
        .map(|geometry| geometry.canonical_frame())
        .ok_or_else(|| failure("lane pose frame", edge))
        .map(Some)
}
