use super::*;
use crate::kernel::conflict::FAIL_WINDOW_GROWTH;

#[test]
fn only_crossings_with_a_window_need_space_before_commit() {
    let plan = Plan::build(None, 4_000, 0, true, |network| {
        network.roads.extend([
            ("u-in", -30., 0.),
            ("u-out", 0., 40.),
            ("v-in", -30., 0.),
            ("v-out", 0., 40.),
        ]);
        network.links.extend([("u-in", "u-out"), ("v-in", "v-out")]);
        network.paths.extend([
            path("u-path", &["u-in", "u-out"], &[0]),
            path("v-path", &["v-in", "v-out"], &[0]),
        ]);
        network.streams.extend([
            stream("u", "u-path", "far", ((1, 0.5), (1, 4.)), &["v"]),
            stream("v", "v-path", "far", ((1, 0.5), (1, 4.)), &[]),
        ]);
        network.streams[2].gap_profile = "ordinary-gap";
    });
    for with_signal in [false, true] {
        let mut scene = plan.scene(3_000);
        scene.place((&["v-in", "v-out"], 0, 29_500, 8_000));
        if with_signal {
            scene.place((ORDINARY, 0, 29_500, 8_000));
        }
        let before = scene.world.capture_snapshot().unwrap();
        FAIL_WINDOW_GROWTH.set(true);
        let result = scene.world.step(TickInput::new(DT));
        let unused = FAIL_WINDOW_GROWTH.replace(false);
        if with_signal {
            assert!(!unused);
            assert_eq!(result, Err(crate::StepError::ConflictScratchAllocFailed));
            assert_eq!(before, scene.world.capture_snapshot().unwrap());
            scene.step();
            assert!(scene.holds(1));
            assert!(
                scene
                    .world
                    .state
                    .clearance_windows(scene.cars[1].vehicle)
                    .is_some()
            );
        } else {
            result.unwrap();
            assert!(unused);
            assert_eq!(
                scene
                    .world
                    .state
                    .committed
                    .conflict
                    .windows
                    .retained_logical_bytes(),
                0
            );
        }
        assert!(scene.holds(0));
        assert!(
            scene
                .world
                .state
                .clearance_windows(scene.cars[0].vehicle)
                .is_none()
        );
    }
}

#[test]
fn window_growth_failure_during_prepare_or_catch_up_is_retryable() {
    let source = Plan::new(None, 8_000, 0, true);
    let target = Plan::new(Some(&source), 4_000, 0, true);
    for during_catch_up in [false, true] {
        let mut scene = source.scene(3_000);
        scene.place((ORDINARY, 0, 29_500, 8_000));
        let transaction = during_catch_up.then(|| begin(&mut scene, &target, 3_000).unwrap());
        scene.step();
        assert!(scene.holds(0));
        let before = scene.world.capture_snapshot().unwrap();
        FAIL_WINDOW_GROWTH.set(true);
        let error = if let Some(mut transaction) = transaction {
            transaction.pump(&mut scene.world).err()
        } else {
            begin(&mut scene, &target, 3_000).err()
        };
        assert!(!FAIL_WINDOW_GROWTH.replace(false));
        assert_eq!(error, Some(crate::CutoverError::StagingAllocFailed));
        assert_eq!(before, scene.world.capture_snapshot().unwrap());
        let transaction = begin(&mut scene, &target, 3_000).unwrap();
        let _published = transaction.commit(&mut scene.world).unwrap();
        assert!(scene.holds(0));
        let windows = scene
            .world
            .state
            .clearance_windows(scene.cars[0].vehicle)
            .unwrap();
        assert_eq!(windows.original.deadline_ms, 14_000);
        assert_eq!(windows.tightest.unwrap().deadline_ms, 10_000);
    }
}
