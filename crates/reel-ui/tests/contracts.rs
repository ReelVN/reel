#[path = "contracts/modal.rs"]
mod modal;
mod support;
#[path = "contracts/touch.rs"]
mod touch;

#[test]
fn composed_anchor_transform_uses_accepted_geometry_for_hits_and_capture() {
    let f = SliderFixture::new();
    let (group, slider, trace) = (f.group, f.slider, f.trace);
    let mut bridge = PresentationBridge::new(f.root, SurfaceEpoch(1), 4);
    let first = bridge.record(FrameId(1)).unwrap();
    bridge.resolve(accept(&first));
    bridge.handle_pointer_event(mouse("down", Point::new(35., 20.)));
    assert_eq!(bridge.root().pointer_capture_target(), Some(slider));
    bridge.edit_widget(group, |mut widget| {
        let mut group = widget.downcast::<StageGroup>();
        group.widget.child_transform = Some(reel_ui::stage::NodeProps {
            x: 150.,
            y: 100.,
            rotation: 90.,
            scale_x: 2.,
            anchor_x: 0.5,
            anchor_y: 0.5,
            ..Default::default()
        });
        group.ctx.request_compose();
    });
    let next = bridge.record(FrameId(2)).unwrap();
    let actual = next.geometry().get(slider).unwrap().window_transform;
    assert!(
        actual
            .as_coeffs()
            .into_iter()
            .zip([0., 2., -1., 0., 175., 10.])
            .all(|(a, b)| (a - b).abs() < 1e-9)
    );
    let new_position = Point::new(165., 60.);
    assert_eq!(next.geometry().hit_test(new_position), Some(slider));
    assert_ne!(
        next.geometry().hit_test(Point::new(160., 205.)),
        Some(slider),
        "parent clip applies after transformation"
    );
    assert_eq!(
        first.geometry().hit_test(Point::new(35., 20.)),
        Some(slider)
    );
    trace.borrow_mut().clear();
    bridge.handle_pointer_event(mouse("move", Point::new(35., 20.)));
    let old_local = trace
        .borrow()
        .iter()
        .rev()
        .find(|o| o.widget == slider && o.kind == "move")
        .unwrap()
        .local
        .unwrap();
    assert_eq!(
        old_local,
        Point::new(25., 10.),
        "unaccepted transforms cannot move input geometry"
    );
    bridge.resolve(accept(&next));
    assert_eq!(bridge.root().pointer_capture_target(), Some(slider));
    trace.borrow_mut().clear();
    bridge.handle_pointer_event(mouse("up", new_position));
    let new_local = trace
        .borrow()
        .iter()
        .rev()
        .find(|o| o.widget == slider && o.kind == "up")
        .unwrap()
        .local
        .unwrap();
    assert!((new_local - Point::new(25., 10.)).hypot() < 1e-9);
    assert_eq!(bridge.root().pointer_capture_target(), None);
    bridge.edit_widget(group, |mut widget| {
        let mut group = widget.downcast::<StageGroup>();
        group.widget.child_transform.as_mut().unwrap().scale_x = 0.;
        group.ctx.request_compose();
    });
    let collapsed = bridge.record(FrameId(3)).unwrap();
    assert_ne!(collapsed.geometry().hit_test(new_position), Some(slider));
    bridge.resolve(accept(&collapsed));
    bridge.handle_pointer_event(mouse("down", new_position));
    assert_eq!(bridge.root().pointer_capture_target(), None);
    assert!(bridge.root().has_widget(slider));
}

#[test]
fn scale_and_pointer_coordinates_change_together_on_acceptance() {
    let f = SliderFixture::new();
    let mut bridge = PresentationBridge::new(f.root, SurfaceEpoch(1), 4);
    let first = bridge.record(FrameId(1)).unwrap();
    bridge.resolve(accept(&first));
    bridge.handle_window_event(WindowEvent::Rescale(2.));
    let second = bridge.record(FrameId(2)).unwrap();
    for (scale, frame) in [(1., &first), (2., &second)] {
        if scale == 2. {
            bridge.resolve(accept(frame));
        }
        let point = Point::new(35. * scale, 20. * scale);
        bridge.handle_pointer_event(mouse("down", point));
        assert_eq!(bridge.root().pointer_capture_target(), Some(f.slider));
        assert_eq!(
            f.trace
                .borrow()
                .iter()
                .rev()
                .find(|o| o.widget == f.slider && o.kind == "down")
                .unwrap()
                .local,
            Some(Point::new(25., 10.))
        );
        bridge.handle_pointer_event(mouse("up", point));
    }
}

#[test]
fn hover_ancestor_removes_target_before_cursor() {
    for active in [false, true] {
        let f = SliderFixture::new();
        let group = f.group;
        let slider = f.slider;
        let mut bridge = PresentationBridge::new(f.root, SurfaceEpoch(1), 4);
        let first = bridge.record(FrameId(1)).unwrap();
        bridge.resolve(accept(&first));
        bridge.edit_widget(group, |mut w| {
            let g = w.downcast::<StageGroup>();
            g.widget.remove_on_hover_enter = !active;
            g.widget.remove_on_active_enter = active;
        });
        bridge.handle_pointer_event(mouse(
            if active { "down" } else { "move" },
            Point::new(35., 20.),
        ));
        assert!(!bridge.root().has_widget(slider));
        assert_eq!(bridge.root().pointer_capture_target(), None);
        assert!(!bridge.root().get_widget(group).unwrap().ctx().has_hovered());
        assert!(!bridge.root().get_widget(group).unwrap().ctx().has_active());
        bridge.handle_pointer_event(mouse("move", Point::new(35., 20.)));
    }
}

#[test]
fn callback_deletion_in_live_and_presented_hover_and_active() {
    for presented in [false, true] {
        for active in [false, true] {
            let mut f = SliderFixture::new();
            if presented {
                let view = f.root.capture_presented_geometry();
                f.root
                    .set_input_geometry_source(InputGeometrySource::Presented(Some(Arc::new(
                        view,
                    ))));
            }
            f.root.edit_widget(f.group, |mut w| {
                let g = w.downcast::<StageGroup>();
                g.widget.remove_on_hover_enter = !active;
                g.widget.remove_on_active_enter = active;
            });
            f.trace.borrow_mut().clear();
            f.root.handle_pointer_event(mouse(
                if active { "down" } else { "move" },
                Point::new(35., 20.),
            ));
            assert!(!f.root.has_widget(f.slider));
            assert_eq!(f.root.pointer_capture_target(), None);
            let group = f.root.get_widget(f.group).unwrap();
            assert!(!group.ctx().has_hovered());
            assert!(!group.ctx().has_active());
            assert_eq!(
                f.trace
                    .borrow()
                    .iter()
                    .filter(|o| o.kind == "cancel" && o.widget == f.slider)
                    .count(),
                usize::from(active)
            );
            f.root
                .handle_pointer_event(mouse("move", Point::new(35., 20.)));
        }
    }
}

use reel_core::identity::{FrameId, SurfaceEpoch};
use reel_ui::bridge::*;
use reel_ui::{
    app::InputGeometrySource,
    core::*,
    kurbo::{Affine, Point, Rect, Size},
};
use std::{cell::RefCell, rc::Rc, sync::Arc};
use support::fixture::*;

fn accept(c: &RecordedSource) -> PresentationNotice {
    notice(c, PresentationOutcome::Accepted(c.key().frame_id()))
}
fn notice(c: &RecordedSource, outcome: PresentationOutcome) -> PresentationNotice {
    PresentationNotice::new(c.key(), c.key().surface_epoch(), outcome)
}

#[test]
fn accessibility_publishes_only_the_accepted_frame_and_recovers_lost_nodes() {
    use reel_ui::app::RenderRootSignal;
    let f = SliderFixture::new();
    let mut bridge = PresentationBridge::new(f.root, SurfaceEpoch(1), 4);
    let published = || {
        f.signals
            .borrow()
            .iter()
            .filter_map(|signal| match signal {
                RenderRootSignal::Accessibility(update) => {
                    Some(update.nodes.iter().any(|(id, _)| id.0 == f.slider.to_raw()))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    bridge.handle_window_event(WindowEvent::EnableAccessTree);
    let first = bridge.record(FrameId(1)).unwrap();
    bridge.resolve(notice(&first, PresentationOutcome::Error));
    let slow = bridge.record(FrameId(2)).unwrap();
    let latest = bridge.record(FrameId(3)).unwrap();
    assert!(published().is_empty());
    bridge.resolve(accept(&latest));
    bridge.resolve(accept(&slow));
    assert_eq!(published(), [true]);
    let last = bridge.record(FrameId(4)).unwrap();
    bridge.handle_window_event(WindowEvent::DisableAccessTree);
    bridge.resolve(accept(&last));
    assert_eq!(published(), [true]);
}

#[test]
fn real_record_gate_first_frame_failures_identity_order_clear_and_epoch() {
    let f = SliderFixture::new();
    let slider = f.slider;
    let group = f.group;
    let trace = f.trace.clone();
    let mut bridge = PresentationBridge::new(f.root, SurfaceEpoch(4), 4);
    bridge.handle_pointer_event(mouse("down", Point::new(35., 20.)));
    assert_eq!(bridge.root().pointer_capture_target(), None);
    let first = bridge.record(FrameId(1)).unwrap();
    assert!(!first.scene().unwrap().is_empty());
    first.scene().unwrap().validate().unwrap();
    assert_eq!(
        bridge.resolve(notice(&first, PresentationOutcome::Accepted(FrameId(99)))),
        NoticeResult::StaleOrForeign
    );
    let wrong_epoch = PresentationNotice::new(
        first.key(),
        SurfaceEpoch(99),
        PresentationOutcome::Accepted(first.key().frame_id()),
    );
    assert_eq!(bridge.resolve(wrong_epoch), NoticeResult::StaleOrForeign);
    assert_eq!(bridge.resolve(accept(&first)), NoticeResult::Accepted);
    assert_eq!(bridge.resolve(accept(&first)), NoticeResult::StaleOrForeign);
    bridge.handle_pointer_event(mouse("down", Point::new(35., 20.)));
    assert_eq!(bridge.root().pointer_capture_target(), Some(slider));
    bridge.edit_widget(group, |mut w| {
        StageGroup::geometry(
            &mut w.downcast(),
            0,
            Point::new(160., 80.),
            Size::new(200., 40.),
        )
    });
    for (id, outcome) in [
        (2, PresentationOutcome::Skipped),
        (3, PresentationOutcome::SurfaceUnavailable),
        (4, PresentationOutcome::Error),
    ] {
        let c = bridge.record(FrameId(id)).unwrap();
        assert_eq!(
            bridge.resolve(notice(&c, outcome)),
            NoticeResult::NotPresented
        );
        bridge.handle_pointer_event(mouse("move", Point::new(35., 20.)));
        assert_eq!(
            trace
                .borrow()
                .iter()
                .rev()
                .find(|o| o.widget == slider)
                .unwrap()
                .size,
            Size::new(100., 30.)
        );
    }
    let second = bridge.record(FrameId(5)).unwrap();
    let third = bridge.record(FrameId(6)).unwrap();
    assert_eq!(bridge.resolve(accept(&third)), NoticeResult::Accepted);
    assert_eq!(
        bridge.root().pointer_capture_target(),
        Some(slider),
        "surviving capture continues across geometry changes"
    );
    assert_eq!(
        bridge.resolve(accept(&second)),
        NoticeResult::StaleOrForeign
    );
    let other = SliderFixture::new();
    let mut other = PresentationBridge::new(other.root, SurfaceEpoch(4), 4);
    let foreign = other.record(FrameId(7)).unwrap();
    let own = bridge.record(FrameId(7)).unwrap();
    assert_eq!(
        bridge.resolve(accept(&foreign)),
        NoticeResult::StaleOrForeign
    );
    assert_eq!(bridge.pending_count(), 1);
    trace.borrow_mut().clear();
    assert!(bridge.replace_surface(SurfaceEpoch(5)));
    assert_eq!(
        trace
            .borrow()
            .iter()
            .filter(|o| o.widget == slider && o.kind == "cancel")
            .count(),
        1
    );
    assert_eq!(bridge.root().pointer_capture_target(), None);
    assert_eq!(bridge.resolve(accept(&own)), NoticeResult::StaleOrForeign);
    assert!(!bridge.replace_surface(SurfaceEpoch(5)));
    bridge.handle_pointer_event(mouse("down", Point::new(35., 20.)));
    assert_eq!(bridge.root().pointer_capture_target(), None);
    let new = bridge.record(FrameId(8)).unwrap();
    assert_eq!(new.key().surface_epoch(), SurfaceEpoch(5));
    assert_eq!(bridge.resolve(accept(&new)), NoticeResult::Accepted);
    bridge.handle_pointer_event(mouse("down", Point::new(185., 90.)));
    assert_eq!(bridge.root().pointer_capture_target(), Some(slider));
    bridge.clear();
    assert_eq!(bridge.root().pointer_capture_target(), None);
}

#[test]
fn missing_children_and_frozen_widgetref_order_include_stashed() {
    let trace = Rc::new(RefCell::new(vec![]));
    let samples = Rc::new(RefCell::new(vec![]));
    let mut inner = StageGroup::new(trace.clone(), 1., Rect::new(0., 0., 150., 100.));
    let a = inner.add(
        image([255, 0, 0, 255]).prepare(),
        Point::ZERO,
        Size::new(10., 10.),
    );
    let b = inner.add(
        image([0, 255, 0, 255]).prepare(),
        Point::new(20., 0.),
        Size::new(10., 10.),
    );
    let stashed = inner.add(
        image([0, 0, 255, 255]).prepare(),
        Point::new(40., 0.),
        Size::new(10., 10.),
    );
    let inner = inner.prepare();
    let inner_id = inner.id();
    let mut parent = StageGroup::new(trace.clone(), 1., Rect::new(0., 0., 400., 300.));
    parent.accepts_pointer = true;
    parent.child_queries = Some(samples.clone());
    parent.query_ids = vec![inner_id];
    parent.add(inner, Point::ZERO, Size::new(150., 100.));
    let parent = parent.prepare();
    let parent_id = parent.id();
    let (mut root, _) = root(parent);
    root.edit_widget(inner_id, |mut w| {
        let mut g = w.downcast::<StageGroup>();
        g.ctx.set_stashed(&mut g.widget.children[2].0, true);
    });
    let (_, view) = root.record_presented_geometry();
    assert!(
        view.get(stashed).unwrap().is_stashed,
        "complete registration includes hidden node"
    );
    root.set_input_geometry_source(InputGeometrySource::Presented(Some(Arc::new(view))));
    let fresh = image([255, 255, 0, 255]).prepare();
    let fresh_id = fresh.id();
    root.edit_widget(inner_id, |mut w| {
        let mut g = w.downcast::<StageGroup>();
        StageGroup::remove(&mut g, 1);
        g.widget.children.swap(0, 1);
        g.widget.add(fresh, Point::ZERO, Size::new(10., 10.));
        g.ctx.children_changed();
    });
    let fresh_group = StageGroup::new(trace.clone(), 1., Rect::new(0., 0., 10., 10.)).prepare();
    let fresh_group_id = fresh_group.id();
    root.edit_widget(parent_id, |mut w| {
        let mut g = w.downcast::<StageGroup>();
        g.widget.query_ids.push(fresh_group_id);
        g.widget
            .add(fresh_group, Point::new(200., 0.), Size::new(10., 10.));
        g.ctx.children_changed();
    });
    root.handle_pointer_event(mouse("move", Point::new(300., 200.)));
    root.handle_pointer_event(mouse("down", Point::new(300., 200.)));
    let s = samples.borrow();
    let frozen = s
        .iter()
        .rev()
        .find(|q| q.phase == "query" && q.id == inner_id)
        .unwrap();
    assert_eq!(
        frozen.children,
        vec![a, stashed],
        "old order; destroyed child filtered; fresh node absent"
    );
    assert!(!frozen.children.contains(&b));
    assert!(!frozen.children.contains(&fresh_id));
    assert!(
        s.iter()
            .any(|q| q.phase == "query" && q.id == fresh_group_id && !q.present)
    );
    assert!(
        s.iter()
            .any(|q| q.phase == "raw" && q.id == fresh_group_id && !q.present)
    );
    drop(s);
    root.set_input_geometry_source(InputGeometrySource::Live);
    root.handle_pointer_event(mouse("move", Point::new(300., 200.)));
    let s = samples.borrow();
    assert_eq!(
        s.iter()
            .rev()
            .find(|q| q.phase == "query" && q.id == inner_id)
            .unwrap()
            .children,
        vec![stashed, a, fresh_id]
    );
}

#[test]
fn view_change_notifies_only_differences_and_uses_old_exit_geometry() {
    let queries = Rc::new(RefCell::new(vec![]));
    let trace = Rc::new(RefCell::new(vec![]));
    let mut group = StageGroup::new(trace.clone(), 1., Rect::new(0., 0., 400., 300.));
    group.queries = Some(queries.clone());
    let make = |q| {
        Observed {
            inner: reel_ui::widgets::Slider::new(0., 1., 0.),
            trace: trace.clone(),
            isolated: false,
            queries: Some(q),
        }
        .prepare()
    };
    let a = group.add(
        make(queries.clone()),
        Point::new(10., 10.),
        Size::new(100., 30.),
    );
    let b = group.add(
        make(queries.clone()),
        Point::new(200., 10.),
        Size::new(100., 30.),
    );
    let group = group.prepare();
    let group_id = group.id();
    let (root, _) = root(group);
    let mut bridge = PresentationBridge::new(root, SurfaceEpoch(1), 4);
    let first = bridge.record(FrameId(1)).unwrap();
    bridge.resolve(accept(&first));
    bridge.handle_pointer_event(mouse("move", Point::new(35., 20.)));
    bridge.edit_widget(group_id, |mut w| {
        let mut g = w.downcast::<StageGroup>();
        StageGroup::geometry(&mut g, 0, Point::new(200., 10.), Size::new(100., 30.));
        StageGroup::geometry(&mut g, 1, Point::new(10., 10.), Size::new(100., 30.));
    });
    let second = bridge.record(FrameId(2)).unwrap();
    queries.borrow_mut().clear();
    bridge.resolve(accept(&second));
    let q = queries.borrow();
    let exit = q
        .iter()
        .find(|q| q.widget == a && q.kind == "hover_exit")
        .unwrap();
    let enter = q
        .iter()
        .find(|q| q.widget == b && q.kind == "hover_enter")
        .unwrap();
    assert_eq!(exit.transform, Affine::translate((10., 10.)));
    assert_eq!(enter.transform, Affine::translate((10., 10.)));
    assert!(
        !q.iter().any(|q| q.widget == group_id
            && (q.kind == "ancestor_hover_exit" || q.kind == "ancestor_hover_enter")),
        "shared parent stays hovered"
    );
    drop(q);
    queries.borrow_mut().clear();
    let third = bridge.record(FrameId(3)).unwrap();
    bridge.resolve(accept(&third));
    assert!(
        !queries
            .borrow()
            .iter()
            .any(|q| q.kind.contains("enter") || q.kind.contains("exit")),
        "identical paths have no notifications"
    );
    bridge.clear();
    assert!(
        queries
            .borrow()
            .iter()
            .any(|q| q.widget == b && q.kind == "hover_exit")
    );
}

#[test]
fn raw_mut_missing_and_animation_live_with_complete_geometry_getters() {
    use reel_ui::{
        layout::Length,
        properties::{BorderWidth, Padding},
    };
    use support::raw_probe::*;
    let samples = Rc::new(RefCell::new(vec![]));
    let trace = Rc::new(RefCell::new(vec![]));
    let probe = RawProbe::new(trace.clone(), samples.clone())
        .prepare()
        .with_props(
            PropertySet::new()
                .with(Padding::all(Length::px(5.)))
                .with(BorderWidth {
                    width: Length::px(2.),
                }),
        );
    let id = probe.id();
    let (mut root, _) = root(probe);
    let own_sample = root
        .get_widget(id)
        .unwrap()
        .downcast::<RawProbe>()
        .unwrap()
        .own_sample
        .clone();
    let own = root.get_widget(id).unwrap();
    let q = own.ctx();
    let expected = (
        q.content_box(),
        q.border_box(),
        q.paint_box(),
        q.bounding_box(),
        q.first_baseline(),
        q.last_baseline(),
        q.clip_path(),
        q.border_box_translation(),
        q.window_transform(),
        q.scale_factor(),
    );
    assert_eq!(expected.4, 7.);
    assert_eq!(expected.5, 11.);
    let (_, view) = root.record_presented_geometry();
    let record = view.get(id).unwrap();
    assert_eq!(record.first_baseline, 7.);
    assert_eq!(record.last_baseline, 11.);
    assert_eq!(record.size.to_rect() - expected.7, expected.1);
    assert_eq!(
        record.clip_path.map(|r| r - expected.7),
        expected.6,
        "clip converts to content coordinates once"
    );
    assert_eq!(
        record.paint_box_insets,
        reel_ui::kurbo::Insets::uniform(10.)
    );
    root.set_input_geometry_source(InputGeometrySource::Presented(Some(Arc::new(view))));
    root.handle_pointer_event(mouse("down", Point::new(100., 100.)));
    assert!(samples.borrow().iter().all(|(_, v)| v.is_some()));
    root.edit_widget(id, |mut w| {
        let mut p = w.downcast::<RawProbe>();
        let fresh = StageGroup::new(trace.clone(), 1., Rect::new(0., 0., 20., 20.))
            .prepare()
            .with_transform(Affine::translate((7., 3.)))
            .to_pod();
        let old = std::mem::replace(&mut p.widget.child, fresh);
        p.ctx.remove_child(old);
        p.ctx.children_changed();
        p.ctx.request_anim_frame();
    });
    root.edit_widget(id, |mut w| {
        w.insert_prop(Padding::all(Length::px(9.)));
    });
    root.handle_window_event(WindowEvent::Rescale(2.));
    samples.borrow_mut().clear();
    root.handle_pointer_event(mouse("down", Point::new(100., 100.)));
    assert_eq!(
        *own_sample.borrow(),
        Some(expected),
        "all own geometric getters use the validated old record"
    );
    assert_eq!(
        samples.borrow().as_slice(),
        &[("pointer_mut", None), ("pointer_shared", None)]
    );
    root.edit_widget(id, |mut w| {
        let mut p = w.downcast::<RawProbe>();
        let (_, raw) = p.ctx.get_raw_mut(&mut p.widget.child).unwrap();
        assert_eq!(raw.transform(), Affine::translate((7., 3.)));
    });
    root.handle_window_event(WindowEvent::AnimFrame(std::time::Duration::from_nanos(1)));
    let s = samples.borrow();
    assert_eq!(
        s.iter().find(|(k, _)| *k == "animation_mut").unwrap().1,
        Some(Affine::translate((7., 3.)))
    );
}

#[test]
fn live_stashing_and_missing_new_view_cancel_alive_capture_once() {
    for missing_view in [false, true] {
        let mut f = SliderFixture::new();
        let trace = f.trace.clone();
        let first = f.root.capture_presented_geometry();
        f.root
            .set_input_geometry_source(InputGeometrySource::Presented(Some(Arc::new(first))));
        f.root
            .handle_pointer_event(mouse("down", Point::new(35., 20.)));
        trace.borrow_mut().clear();
        if missing_view {
            let other = SliderFixture::new();
            let view = other.root.capture_presented_geometry();
            f.root
                .set_input_geometry_source(InputGeometrySource::Presented(Some(Arc::new(view))));
        } else {
            f.root.edit_widget(f.group, |mut w| {
                let mut g = w.downcast::<StageGroup>();
                g.ctx.set_stashed(&mut g.widget.children[0].0, true);
            });
        }
        assert_eq!(f.root.pointer_capture_target(), None);
        let t = trace.borrow();
        let terminal = t
            .iter()
            .filter(|s| s.widget == f.slider && s.kind == "cancel")
            .collect::<Vec<_>>();
        assert_eq!(terminal.len(), 1);
        assert_eq!(terminal[0].size, Size::new(100., 30.));
        drop(t);
        f.root
            .handle_pointer_event(mouse("down", Point::new(35., 20.)));
        assert_eq!(f.root.pointer_capture_target(), None);
    }
}

#[test]
fn accepting_frozen_hidden_target_or_ancestor_cancels_old_visible_capture_once() {
    for ancestor in [false, true] {
        let trace = Rc::new(RefCell::new(vec![]));
        let mut inner = StageGroup::new(trace.clone(), 1., Rect::new(0., 0., 300., 200.));
        let slider = inner.add(
            Observed {
                inner: reel_ui::widgets::Slider::new(0., 1., 0.),
                trace: trace.clone(),
                isolated: false,
                queries: None,
            }
            .prepare(),
            Point::new(10., 10.),
            Size::new(100., 30.),
        );
        let inner = inner.prepare();
        let inner_id = inner.id();
        let mut outer = StageGroup::new(trace.clone(), 1., Rect::new(0., 0., 400., 300.));
        outer.add(inner, Point::ZERO, Size::new(300., 200.));
        let outer = outer.prepare();
        let outer_id = outer.id();
        let (root, signals) = root(outer);
        let mut bridge = PresentationBridge::new(root, SurfaceEpoch(1), 4);
        let visible = bridge.record(FrameId(1)).unwrap();
        assert_eq!(bridge.resolve(accept(&visible)), NoticeResult::Accepted);
        let parent = if ancestor { outer_id } else { inner_id };
        let stash = |bridge: &mut PresentationBridge, stashed| {
            bridge.edit_widget(parent, |mut w| {
                let mut g = w.downcast::<StageGroup>();
                g.ctx.set_stashed(&mut g.widget.children[0].0, stashed);
            });
        };
        stash(&mut bridge, true);
        let hidden = bridge.record(FrameId(2)).unwrap();
        assert!(hidden.geometry().get(slider).unwrap().is_stashed);
        if ancestor {
            assert!(hidden.geometry().get(inner_id).unwrap().is_stashed);
        }
        stash(&mut bridge, false);
        // A remains selected: live unstash makes its visible Slider eligible again.
        bridge.handle_pointer_event(mouse("down", Point::new(35., 20.)));
        assert_eq!(bridge.root().pointer_capture_target(), Some(slider));
        trace.borrow_mut().clear();
        signals.borrow_mut().clear();
        assert_eq!(bridge.resolve(accept(&hidden)), NoticeResult::Accepted);
        assert_eq!(
            bridge.root().pointer_capture_target(),
            None,
            "accepted hidden record invalidates capture: ancestor={ancestor}"
        );
        let cancels: Vec<_> = trace
            .borrow()
            .iter()
            .filter(|s| s.widget == slider && s.kind == "cancel")
            .cloned()
            .collect();
        assert_eq!(cancels.len(), 1);
        assert_eq!(cancels[0].size, Size::new(100., 30.));
        bridge.handle_pointer_event(mouse("move", Point::new(80., 20.)));
        bridge.handle_pointer_event(mouse("down", Point::new(35., 20.)));
        bridge.handle_pointer_event(mouse("up", Point::new(35., 20.)));
        assert_eq!(bridge.root().pointer_capture_target(), None);
        assert_eq!(
            trace
                .borrow()
                .iter()
                .filter(|s| s.widget == slider)
                .map(|s| s.kind)
                .collect::<Vec<_>>(),
            vec!["cancel"],
            "hidden accepted projection suppresses subsequent Slider events"
        );
        assert!(
            !signals
                .borrow()
                .iter()
                .any(|s| matches!(s, reel_ui::app::RenderRootSignal::Action(..)))
        );
        let visible_again = bridge.record(FrameId(3)).unwrap();
        assert_eq!(
            bridge.resolve(accept(&visible_again)),
            NoticeResult::Accepted
        );
        bridge.handle_pointer_event(mouse("down", Point::new(35., 20.)));
        assert_eq!(bridge.root().pointer_capture_target(), Some(slider));
        bridge.handle_pointer_event(mouse("up", Point::new(35., 20.)));
        assert_eq!(bridge.root().pointer_capture_target(), None);
        assert_eq!(
            trace
                .borrow()
                .iter()
                .filter(|s| s.widget == slider && s.kind == "cancel")
                .count(),
            1
        );
    }
}
