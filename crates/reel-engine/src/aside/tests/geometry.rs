use super::models::{drive, prepared};
use super::*;
use crate::aside::{GeometryReply, NodeGeometry};
use reel_ui::stage::NodeKind;
fn done(vm: &Session) -> bool {
    vm.stage()
        .nodes()
        .any(|node| node.kind == NodeKind::Text("done".into()))
}
fn reply(sequence: u64) -> GeometryReply {
    GeometryReply {
        sequence,
        geometry: Some(NodeGeometry {
            width: 20.,
            height: 30.,
            bounds: [10., 11., 20., 30.],
            transform: [1., 0., 0., 1., 10., 11.],
            text_end: Some([25., 41.]),
            text_caret: Some([25., 11., 0., 30.]),
            reveal_caret: Some([19., 11., 0., 30.]),
            reveal: None,
        }),
    }
}

#[test]
fn geometry_results_wait_for_geometry_and_acceptance_and_are_readonly_and_reusable() {
    let mut vm = prepared(
        r#"use reel::types::{GeometryRequest,Presentation,Geometry,Bounds,Transform,Point};
            fn change_x(value){value.x=0;}
            fn inspect(g:Geometry,b:Bounds,t:Transform,p:Point)->float{g.width+b.x+t.tx+p.y}
            fn opening(){ story.play("layout", 0); }
            fn layout(data){
            let target=stack(width:20,height:30);stage.replace(target);
            let request:GeometryRequest=stage.geometry(target);
            let presentation:Presentation=request;
            let cancel = presentation.cancel;
            let g:Geometry=await request;
            if inspect(g,g.bounds,g.transform,g.text_end)!=81.0 {throw "typed geometry";}
            if g.width!=20 || g.height!=30 || g.bounds.x!=10 || g.transform.tx!=10 {throw "wrong geometry";}
            if g.text_end.x!=25 || g.text_end.y!=41 {throw "wrong text endpoint";}
            if g.text_caret.x!=25 || g.text_caret.y+g.text_caret.height/2.0!=26.0 {throw "wrong caret center";}
            if g.reveal_caret.x!=19 || !(g.reveal_caret is Bounds) {throw "wrong reveal caret";}
            let mut readonly=false;try{change_x(g.bounds);}catch e{readonly=true;}
            if !readonly {throw "mutable geometry";}
            readonly=false;try{change_x(g.text_caret);}catch e{readonly=true;}
            if !readonly {throw "mutable caret";}
            readonly=false;try{change_x(g.reveal_caret);}catch e{readonly=true;}
            if !readonly {throw "mutable reveal caret";}
            readonly=false;try{change_x(g.text_end);}catch e{readonly=true;}
            if !readonly {throw "mutable text endpoint";}
            try { await stage.geometry(target); throw "lost rejection"; }
            catch error { if error.code != "GeometryUnavailable" {throw error;} }
            target.remove();
            if (await request).bounds.x!=10 || (await request).text_end.y!=41 || cancel(){throw "terminal result lost";}
            stage.replace(text("done"));
            narrator("save");
        }"#,
    );
    drive(&mut vm, true);
    collect(&mut vm);
    let sequence = vm.geometry_queries().next().unwrap().unwrap().sequence;
    vm.accept_presentation(sequence).unwrap();
    drive(&mut vm, true);
    assert!(!done(&vm), "watermark alone cannot invent geometry");
    let identity = vm.stage().identity().clone();
    vm.accept_geometry(&identity, &[reply(sequence + 1)])
        .unwrap();
    drive(&mut vm, true);
    assert!(!done(&vm));
    vm.accept_geometry(&identity, &[reply(sequence)]).unwrap();
    assert!(
        vm.geometry_queries().next().is_none(),
        "an accepted outcome is frozen while delivery is pending"
    );
    let mut later = reply(sequence);
    later.geometry.as_mut().unwrap().width = 99.;
    vm.accept_geometry(&identity, &[later]).unwrap();
    drive(&mut vm, true);
    let sequence = vm.geometry_queries().next().unwrap().unwrap().sequence;
    vm.accept_geometry(&identity, &[GeometryReply { sequence, geometry: None }]).unwrap();
    drive(&mut vm, true);
    assert!(done(&vm));
    let mut wire = Vec::new();
    vm.story_save(&None).unwrap().write_to(&mut wire).unwrap();
    let save = crate::aside::story::StorySave::decode(&wire).unwrap();
    vm.begin_jump(&mut None, save).unwrap();
    assert!(vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0).unwrap());
    vm.commit_jump(&mut None).unwrap();
    assert!(done(&vm));
    collect(&mut vm);
    assert!(vm.geometry_queries().next().is_none());
}
#[test]
fn geometry_wait_ignores_replies_from_a_different_stage() {
    let mut vm = prepared(
        r#"fn opening(){let target=stack();stage.replace(target);
            let g=await stage.geometry(target);if g.width!=20 || g.text_end.x!=25{throw "geometry changed";}stage.replace(text("done"));}"#,
    );
    drive(&mut vm, true);
    let other = reel_ui::stage::StageIdentity::default();
    let sequence = vm.geometry_queries().next().unwrap().unwrap().sequence;
    vm.accept_geometry(&other, &[reply(sequence)]).unwrap();
    vm.accept_presentation(sequence).unwrap();
    drive(&mut vm, true);
    assert!(!done(&vm));
    let identity = vm.stage().identity().clone();
    vm.accept_geometry(&identity, &[reply(sequence)]).unwrap();
    vm.accept_presentation(sequence).unwrap();
    drive(&mut vm, true);
    assert!(done(&vm));
}
