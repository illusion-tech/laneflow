//! 整个路口规划完仍有机动取不到连接时，单独为它们补。
//!
//! 前面的规划以整个路口为单位取舍，缺连接的机动只能用其他机动留下的位置。这里先为它定接点，
//! 其他机动的接点可以随之改动，连接新靠近同一路口的其他车道时，那些车道的接点也一起后移；但
//! 原来取得连接的机动都不能失去连接。先照通常的来回拐上限补，补不上的再放宽上限。只有补上的
//! 机动放宽，其他机动仍照通常的上限。

use super::*;

impl<'a, 'p> Planner<'a, 'p> {
    /// 为 `best` 里没有取得连接的机动补连接，补上后重新改选和缩短。没有缺连接的机动时原样返回。
    pub(super) fn complete(&self, mut best: Attempt<'a, 'p>) -> JunctionPlan<'p> {
        let missing = best.plan.missing.len();
        if missing == 0 {
            return best.plan;
        }
        let mut planner = self.with_maneuvers(self.maneuvers.clone());
        // 补上的机动所用的接点，后面补别的机动时不再改动。
        let mut pinned = Stations::new();
        for relaxed in [false, true] {
            planner.complete_within(&mut best, &mut pinned, relaxed);
        }
        if best.plan.missing.len() < missing {
            planner.improve(&mut best);
            planner.shorten(&mut best);
        }
        (self.blocking.borrow_mut()).extend(planner.blocking.borrow().iter());
        best.plan
    }

    /// 按通常的上限或放宽的上限逐条补，直到一轮下来没有新补上的。
    fn complete_within(
        &mut self,
        best: &mut Attempt<'a, 'p>,
        pinned: &mut Stations<'a>,
        relaxed: bool,
    ) {
        loop {
            let missing = best.plan.missing.len();
            for index in 0..self.maneuvers.len() {
                if !best.plan.lacks(self.maneuvers[index].path_id) {
                    continue;
                }
                self.maneuvers[index].relaxed = relaxed;
                match self.connect_missing(index, best, pinned) {
                    Some((stations, attempt)) => {
                        *pinned = stations;
                        *best = attempt;
                    }
                    None => self.maneuvers[index].relaxed = false,
                }
            }
            if best.plan.missing.len() == missing {
                return;
            }
        }
    }

    /// 为第 `index` 条机动补上连接，返回不再改动的接点和整个路口的结果。
    ///
    /// 候选依次由 [`Search::each`] 交出：先是一次转过去的转弯，从大到小各级半径，同一级里两端合计
    /// 占用短的接点在前；一条转弯也没有交出时，才试直接连接两端的曲线，也是占用短的在前。同一路口
    /// 的车道让得开的候选才为它重算整个路口，至多 [`IMPROVEMENT_TRIALS`] 次，取第一份补得上的结果，
    /// 所以取得的不一定是占用最短的。
    fn connect_missing(
        &self,
        index: usize,
        best: &Attempt<'a, 'p>,
        pinned: &Stations<'a>,
    ) -> Option<(Stations<'a>, Attempt<'a, 'p>)> {
        let maneuver = &self.maneuvers[index];
        let keys = maneuver.keys();
        let mut open = best.stations.clone();
        for key in &keys {
            if !pinned.contains_key(key) {
                open.remove(key);
            }
        }
        let farthest = (keys.iter())
            .filter_map(|&key| Some((key, self.ends[&key].as_ref().ok()?.farthest_trial())))
            .collect();
        let mut search = (self.search(maneuver, &open, &[&farthest], Preference::Shortest)).ok()?;
        // 同一路口的车道可以后移，由 `make_room` 核对。
        search.judge.lanes.retain(|lane| {
            let sides = [Side::Entry, Side::Exit];
            !(sides.iter()).any(|&side| self.ends.contains_key(&(lane.id, side)))
        });
        let ends = search.ends;
        // 别的缺连接的机动各有自己的一次，这里不为它们放开接点。
        let settled: Vec<_> = (best.plan.missing.iter())
            .map(|&(id, _)| id)
            .filter(|&id| id != maneuver.path_id)
            .collect();
        let mut tried = 0;
        let mut found = None;
        search.each(&mut |pair, connection| {
            let points = &connection.points;
            let Some(moved) = self.make_room(maneuver, ends, &open, pinned, pair, points) else {
                return ControlFlow::Continue(());
            };
            let mut fixed = pinned.clone();
            fixed.extend(stations_at(keys, pair));
            fixed.extend(moved);
            tried += 1;
            let attempt = self.follow(&open, &fixed, &settled);
            if attempt.adds_to(best) {
                found = Some((fixed, attempt));
            }
            if found.is_some() || tried == IMPROVEMENT_TRIALS {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        });
        found
    }

    /// 把 `points` 新靠近的同一路口的车道逐档后移到不再靠近，返回它们的接点。有车道移不开，或它的
    /// 接点已在 `pinned` 中时返回 `None`。
    fn make_room(
        &self,
        maneuver: &Maneuver<'a, 'p>,
        ends: [&LaneEnd<'a>; 2],
        open: &Stations<'a>,
        pinned: &Stations<'a>,
        pair: Pair,
        points: &[Point],
    ) -> Option<Stations<'a>> {
        let mut stations = open.clone();
        let mut moved = Stations::new();
        loop {
            let lanes = self.lanes_beside(maneuver, &stations);
            let Some(lane) = nears(&lanes, ends, &maneuver.internal, pair, points) else {
                return Some(moved);
            };
            let (&key, end) = [Side::Entry, Side::Exit]
                .into_iter()
                .filter_map(|side| self.ends.get_key_value(&(lane, side)))
                .find(|(key, _)| !pinned.contains_key(key))?;
            let end = end.as_ref().ok()?;
            let now = (stations.get(&key)).map_or(0.0, |&station| end.occupied_m(station));
            let next = (end.trial_stations().into_iter())
                .find(|&station| end.occupied_m(station) > now)?;
            stations.insert(key, next);
            moved.insert(key, next);
        }
    }
}

impl JunctionPlan<'_> {
    /// `path_id` 是否没有取得连接。
    fn lacks(&self, path_id: &str) -> bool {
        self.missing.iter().any(|&(id, _)| id == path_id)
    }
}

impl Attempt<'_, '_> {
    /// 比 `current` 多取得连接，并且 `current` 里取得连接的机动都还有连接。
    fn adds_to(&self, current: &Self) -> bool {
        let (new, old) = (&self.plan.missing, &current.plan);
        new.len() < old.missing.len() && new.iter().all(|(id, _)| old.lacks(id))
    }
}
