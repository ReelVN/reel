//! Source cases through package verification, small slices, and interleaved GC.
use super::*;

#[test]
fn sequence_search_mapping_and_records() {
    for (source, expected) in [
        (
            r#"fn main() {
                let record = {name:"Ada"};
                let values = [null, 0, 42, 42.0, "文字", (1, ("中文", record)), record];
                if values.find(42.0)!=2 || !values.contains(value:42) {throw "numeric equality";}
                if values.find(false)!=null || values.find(null)!=0 {throw "null or boolean";}
                if values.find((1.0,("中文",record)))!=5 {throw "tuple equality";}
                if values.contains({name:"Ada"}) || values.find(record)!=6 {throw "record identity";}
                if [].contains(null) || [].find(null)!=null {throw "empty array";}
                if (1,"two").find("two")!=1 || !(1,"two").contains(1.0) {throw "tuple receiver";}
                let find = values.find;
                let contains = values.contains;
                if find(value:"文字")!=4 || !contains(null) {throw "bound methods";}
                let nan = (1e308*1e308)-(1e308*1e308);
                if [nan].contains(nan) || [(nan,)].contains((nan,)) {throw "nan equality";}
                if [9007199254740993].contains(9007199254740992.0) {throw "exact integer comparison";}
                let indexed = {};
                for i in 0..16 { indexed[i] = i; }
                let wide = 1 << 53;
                indexed[wide] = 17;
                indexed[wide+1] = 18;
                indexed[9007199254740992.0] = 19;
                if indexed[wide] != 19 || indexed[9007199254740993] != 18 || indexed.len() != 18 {throw "wide keys";}
                if f"{wide+1}" != "9007199254740993" {throw "wide text";}
                let mut rejected=0;
                fn unknown(value){value}
                let dynamic=unknown(values);
                try {dynamic.find();} catch e {rejected+=1;}
                try {dynamic.contains(other:1);} catch e {rejected+=1;}
                try {dynamic.find(1,2);} catch e {rejected+=1;}
                if rejected!=3 {throw "argument contracts";}
                42
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let mut calls = 0;
                let values = [20, 22, 100];
                let first = values.first_where(|item| { calls += 1; item > 20 });
                if calls != 2 || first != 22 || !values.any(|item| item == 20)
                    || ().any(|item| true) { throw "predicate scan"; }
                let mut visited = 0;
                if values.all(|item| { visited += 1; item != 22 })
                    || visited != 2 || !().all(|item| false)
                    || values.index_where(|item| item > 20) != 1
                    || values.index_where(|item| item < 0) != null
                    || values.count(|item| item > 20) != 2
                    || ().count(|item| true) != 0 {
                    throw "collection queries";
                }
                let shared = {value: 20};
                let filtered = (null, shared, 22).filter(|item| item != null);
                let mapped = filtered.map(transform: |item| if item == shared { item.value } else { item });
                if filtered.len() != 2 || filtered[0] != shared || mapped.len() != 2
                    || mapped[0] != 20 || mapped[1] != 22 || ().map(|item| item).len() != 0
                    || [].filter(|item| true).len() != 0 {
                    throw "new sequence";
                }
                let large = [].resize(161, value: 7).map(|item| item + 1);
                if large.len() != 161 || large[160] != 8 { throw "metered output growth"; }
                let mut failed = 0;
                let mut published = null;
                try {
                    published = values.map(|item| { if item == 22 { throw "transform"; } item });
                } catch e { if e == "transform" { failed += 1; } }
                try {
                    published = values.filter(|item| { if item == 22 { values[2] = 99; } true });
                } catch e { failed += 1; }
                if failed != 2 || published != null || values[2] != 99 {
                    throw "partial output escaped";
                }
                let entries = {existing: null};
                if entries.get_or_insert_with("existing", || { throw "factory ran"; }) != null {
                    throw "stored null was lost";
                }
                let second = entries.get_or_insert_with("new", || { calls += 1; 20 });
                let current = entries.get_or_insert_with("competing", || {
                    entries.competing = 7;
                    8
                });
                if calls != 3 || current != 7 || entries.new != 20 {
                    throw "entry factory";
                }
                first + second
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let {value: item, index} = {value: 20, index: 2};
                let mut total = item + index;
                for {field} in [{field: 20}] { total += field; }
                total
            }"#,
            42,
        ),
        (
            r#"fn single(value) { {value,} }
            fn main() {
                let mut width = 20;
                let height = 22;
                fn advance() { width += 1; width }
                let parts = {width, next: advance(), height};
                let result = if true {
                    let width = parts.width;
                    {width, height}
                } else { {} };
                let single_field = single(parts.next);
                if width != 21 || single_field.value != 21 || ({height}).height != 22 {
                    throw "shorthand record fields";
                }
                result.width + result.height
            }"#,
            42,
        ),
        (
            r#"fn options(flag) {
                if flag { {accept: [40]} } else { {back: [2]} }
            }
            fn empty_block() { {} }
            fn empty_dict() { ({}) }
            fn main() {
                let mut calls=0;
                fn key() { calls+=1; "answer" }
                let keys=["answer"];
                let first=if true { {[keys[0]]: options(true).accept[0]} }
                    else { {back: 0} };
                let second=if false { {unused: key()} }
                    else { {[key()]: options(false).back[0]} };
                let copy=|| { {...first, f"{"中文"}": second.answer} };
                let result=match 1 { _ => { {answer: copy().answer + copy()["中文"]} } };
                let mut visits=0;
                { outer: loop { visits+=1; break outer; } }
                { outer: while true { visits+=1; break outer; } }
                { outer: for item in [1] { visits+=1; break outer; } }
                if calls!=1 || visits!=3 || empty_block()!=null || empty_dict().len()!=0 {
                    throw "dict/block selection changed execution";
                }
                result.answer
            }"#,
            42,
        ),
    ] {
        assert_source_result(source, expected);
    }
}

#[test]
fn patterns_guards_and_enum_payloads() {
    for (source, expected) in [
        (
            r#"fn main() {
                let mut calls=0; let mut guards=0;
                fn source(){calls+=1; "hello"}
                fn guard(){guards+=1; false}
                let result=match source() {
                    "other" if guard() => 0,
                    ("hello" | "hi") if guard() => 0,
                    name is string if name=="hello" => 40,
                    _ => 0,
                };
                if calls!=1 || guards!=1 {throw "evaluation order";}
                fn scalar(value) {match value {
                    -9223372036854775808 => 1,
                    -2.5 => 2,
                    true => 3,
                    false => 4,
                    null => 5,
                    x is int | x is string => if x==7 {6} else {7},
                    _ => 8,
                }}
                if scalar(-9223372036854775808)!=1 || scalar(-2.5)!=2 {throw "negative";}
                if scalar(true)!=3 || scalar(false)!=4 || scalar(null)!=5 {throw "literal";}
                if scalar(7)!=6 || scalar("中")!=7 || scalar([])!=8 {throw "typed OR";}
                result+calls+guards
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let callbacks=[]; let rejected=[];
                fn reject(callback){rejected.append(callback); false}
                for seed in [10,20] {
                    match seed {
                        item if reject(||item) => {throw "guard";},
                        item => {callbacks.append(||item);},
                    };
                }
                if rejected[0]()!=10 || rejected[1]()!=20 {throw "rejected captures";}
                if callbacks[0]()!=10 || callbacks[1]()!=20 {throw "accepted captures";}
                let mut sum=0;
                for seed in 0..5 {
                    try {match seed {0=>{continue;}, 4=>{break;}, n=>{sum+=n;}};}
                    finally {sum+=1;}
                }
                fn classify(value) {match value {1=>{return 20;}, _=>{return 22;}}}
                if sum!=11 {throw "match cleanup";}
                classify(1)+classify(null)
            }"#,
            42,
        ),
        (
            r#"fn points(result: {game: string, score: int, outcome: string}) -> int {
                match result {
                    {game: _, outcome: "won", score} if score > 0 => score,
                    _ => 0,
                }
            }
            fn classify(event: any) -> int {
                match event {
                    (value, {kind: "selected"}) | {code: 2, value} if value > 0 => value,
                    _ => 0,
                }
            }
            fn main() {
                if classify((11, {kind: "other"})) != 0
                    || classify({code:2, other:13}) != 0
                    || classify({code:2, value:13, other:null}) != 0
                    || classify({code:2, value:0}) != 0 {
                    throw "fall through";
                }
                let callbacks=[];
                for event in [(5, {kind: "selected"}), {value:10, code:2}] {
                    match event {
                        (value, _) | {value, code:_} => { callbacks.append(||value); },
                        _ => { throw "projection"; },
                    };
                }
                callbacks[0]()+callbacks[1]()+points({game:"Pong", score:27, outcome:"won"})
            }"#,
            42,
        ),
        (
            r#"enum Menu {
                Back,
                Load(hint: string, slot: int),
                Stay,
            }
            fn score(menu: Menu) -> int {
                match menu {
                    Menu.Load {slot, hint: "resume"} if slot > 0 => slot,
                    Menu.Load {slot, ..} => slot + 2,
                    Menu.Back | Menu.Stay => 0,
                }
            }
            fn main() {
                let mut order = "";
                fn slot() { order += "s"; 39 }
                fn hint() { order += "h"; "resume" }
                let menu = Menu.Load(slot: slot(), hint: hint());
                if order != "sh" || score(Menu.Back) != 0 || score(Menu.Stay) != 0 {
                    throw "arguments or scalar case";
                }
                if !(menu is Menu) || ("bad" is Menu) { throw "enum type admission"; }
                let bad: any = ("main::Menu::Load", {slot: "bad", hint: "resume"});
                if match bad { Menu.Load => true, _ => false } { throw "malformed payload"; }
                if let Menu.Load {slot, ..} = menu {
                    if slot != 39 { throw "if let payload"; }
                } else { throw "if let missed payload"; }
                score(menu) + score(Menu.Load("new", 1))
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let mut reads = 0;
                fn input(value) { reads += 1; value }
                let data = {kind: "card", id: 2, extra: null, has_own: false};
                let value = if let {kind: "card", id, extra: _, ..} = input(data) { id } else { 0 };
                if reads != 1 || value != 2 { throw "one evaluation"; }
                let id = 40;
                let absent = if let {id, missing: _, ..} = data { id } else { id + value };
                if match data { {kind: "card", id} => true, _ => false } { throw "exact record"; }
                if let {..} = 0 { throw "dict required"; }
                if let false = true { throw "literal test"; }
                let callbacks = [];
                for row in [data, {id: 4}] {
                    if let {id, ..} = row { callbacks.append(|| id); }
                }
                if callbacks[0]() != 2 || callbacks[1]() != 4 { throw "fresh bindings"; }
                absent
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let mut caught=0; let mut cleaned=0;
                fn classify(value){match value {1=>10, "name"=>20}}
                fn reject(){throw "guard";}
                try {classify(2);} catch e {caught+=1;} finally {cleaned+=1;}
                try {match 7 {n if reject() =>n, _=>0};}
                catch e {if e=="guard" {caught+=1;}} finally {cleaned+=1;}
                if caught==2 && cleaned==2 {42} else {0}
            }"#,
            42,
        ),
    ] {
        assert_source_result(source, expected);
    }
}

#[test]
fn named_arguments_bind_by_name_after_source_order_evaluation() {
    let compiled = compile_source(
        r#"fn pair(a, b) { a * 10 + b }
        fn rotate(a, b, c) {
            if a == 1 { return rotate(c: 3, a: 4, b: 2); }
            a * 100 + b * 10 + c
        }
        fn main() {
            if rotate(1, 0, 0) != 423 { throw "recursive permutation"; }
            let mut n = 0;
            fn next() { n += 1; n }
            if pair(b: next(), a: next()) != 21 { throw "evaluation order"; }
            pair(b: 2, a: 1)
        }"#,
    );
    let main = function_id(compiled.program.package(), "main");
    let mut vm = load_initialized(compiled.program, compiled.entry, false);
    for deadline_ns in [None, Some(2_000_000)] {
        let task = vm
            .start(main, &[], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let budget = SliceBudget {
            deadline_ns,
            ..Default::default()
        };
        let RunOutcome::Returned(id) = vm.run_slice(task, budget, || 0).unwrap() else {
            panic!("named call failed with deadline {deadline_ns:?}");
        };
        assert_eq!(vm.delivery_value(id).unwrap().as_int(), Some(12));
        vm.discard_delivery(id).unwrap();
    }
}

#[test]
fn named_spreads_and_builtin_argument_binding() {
    for (source, expected) in [
        (
            r#"fn main() {
                fn render(a, b=20, children=[]) { a+b+children.len() }
                fn forward(callback, values, options) { callback(...values,...options) }
                if forward(render,[19],{b:22,children:[0]})!=42 {throw "forward";}
                let with_children=render(...{b:40,a:2}) {null;};
                if with_children!=42 {throw "children";}
                if render(a:20,...{b:22})!=42 {throw "named then dict";}
                fn defaults(a, b=a+1) {a+b}
                if defaults(...{a:20})!=41 {throw "default prefix";}
                fn values(a=7,...rest) {rest}
                if values(...{a:1}).len()!=0 {throw "empty rest";}
                42
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let shared={n:1}; let options={a:shared,b:2};
                fn change(){options.a=null;options.b=9;shared.n=40;2}
                fn f(a,b,c){a.n+b+c}
                if f(...options,c:change())!=44 {throw "shallow capture";}
                fn style(a,b,c){if a==false && b==0 && c==null {42}else{0}}
                style(...{...{a:true,b:8,c:9},...{a:false,b:0,c:null}})
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let mut evaluated=0; let mut entered=0; let mut caught=0;
                fn effect(){evaluated+=1;9}
                fn f(a,b=0,...rest){entered+=1;0}
                try {f(...{a:1},a:effect());} catch e {caught+=1;}
                try {f(...{unknown:1},b:effect());} catch e {caught+=1;}
                try {f(...{b:1},effect());} catch e {caught+=1;}
                try {f(...{a:1},...{a:effect()});} catch e {caught+=1;}
                try {f(...{rest:[]},b:effect());} catch e {caught+=1;}
                try {f(...{[3]:1},b:effect());} catch e {caught+=1;}
                if evaluated!=5 || entered!=0 || caught!=6 {throw "evaluation/binding boundary";}
                fn with_children(children=[]){entered+=1;}
                fn child(){evaluated+=1;null}
                try {with_children(...{children:[]}) {child();};} catch e {caught+=1;}
                if evaluated==6 && entered==0 && caught==7 {42} else {0}
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let a=[1,2]; let resize=a.resize;
                fn unknown(value){value}
                let dynamic=unknown(a);
                resize(...{value:8,length:4});
                if a.len()!=4 || a[3]!=8 {throw "bound builtin";}
                a.insert(index:1,...{value:3});
                if a.remove(...{index:1})!=3 {throw "builtin names";}
                if !"中文🙂".starts_with(...{prefix:"中文"}) {throw "string builtin";}
                if !({key:1}).has_own(...{key:"key"}) {throw "dict builtin";}
                let mut caught=0;
                try {dynamic.resize(...{length:6},...{length:8});} catch e {caught+=1;}
                try {dynamic.insert(...{value:1},0);} catch e {caught+=1;}
                try {dynamic.append(...{value:1});} catch e {caught+=1;}
                if caught==3 && a.len()==4 {42} else {0}
            }"#,
            42,
        ),
    ] {
        assert_source_result(source, expected);
    }
}

#[test]
fn unicode_operations_and_invalid_arguments() {
    for (source, expected) in [
        (
            r#"fn main() {
            let s="A中🙂é\0";
            if s.byte_len()!=12 || s.scalar_count()!=6 {throw "text units";}
            if s.slice_bytes(range:1..8)!="中🙂" || s.slice_scalars(1..=2)!="中🙂" {throw "slice";}
            let cut=s.slice_scalars;
            if cut(range:4..5)!="́" || cut(6..6)!="" || s.slice_bytes(12..12)!="" {throw "scalar boundary";}
            if !s.starts_with(prefix:"A中") || !s.ends_with(suffix:"é\0") {throw "prefix/suffix";}
            if s.starts_with("中") || s.ends_with("A") || s.starts_with(s+"x") {throw "mismatch";}
            if !s.starts_with("") || !"".ends_with("") || "".byte_len()!=0 || "".scalar_count()!=0 {throw "empty text";}
            if s.find(pattern: "🙂e") != 2 || !s.contains("\0") || "abc".find("bc") != 1 {
                throw "substring index";
            }
            if "é".contains("é") || "é".find("é") != null || "".find("") != 0 {
                throw "literal substrings";
            }
            if " · ".join(items:["中","🙂",""])!="中 · 🙂 · " {throw "join array";}
            if "".join(("e","́","\0"))!="é\0" || "x".join([])!="" || "x".join(())!="" {throw "join tuple";}
            if "x".join([""])!="" || "x".join(["",""])!="x" {throw "empty elements";}
            if "é"=="é" {throw "implicit normalization";}
            if "EMily中Éß🙂".to_ascii_lowercase()!="emily中Éß🙂" {throw "ASCII lower";}
            if "emILY中éß🙂".to_ascii_uppercase()!="EMILY中éß🙂" {throw "ASCII upper";}
            let lower="".to_ascii_lowercase;
            if lower()!="" || "".to_ascii_uppercase()!="" {throw "empty case";}
            42
        }"#,
            42,
        ),
        (
            r#"fn main() {
            let voice = "voice/風景/キャラ_014.ogg".split("/");
            let prefix = voice[voice.len() - 1].split("_")[0];
            if prefix != "キャラ" { throw "speaker prefix"; }
            let marked = "雪《ゆき》と星《ほし》".replace("《", "(").replace("》", ")");
            if marked != "雪(ゆき)と星(ほし)" { throw "ruby delimiters"; }
            if "雪🙂".replace("", "|") != "|雪|🙂|" { throw "empty pattern"; }
            let path = "art.png/顔.png";
            let stem = path.strip_suffix(suffix: ".png");
            let asset = if stem != null { stem + ".webp" } else { path };
            if asset != "art.png/顔.webp" { throw "image suffix"; }
            if "猫🙂猫".strip_prefix(prefix: "猫") != "🙂猫"
                || "猫🙂猫".strip_suffix("🙂猫") != "猫" { throw "unicode strip"; }
            if "猫".strip_prefix("🙂") != null || "abc".strip_suffix("ade") != null {
                throw "absent strip";
            }
            if "猫".strip_prefix("") != "猫" || "猫".strip_suffix("猫") != "" {
                throw "empty strip";
            }
            42
        }"#,
            42,
        ),
        (
            r#"fn main() {
            let s="A中🙂é\0"; let mut caught=0;
            fn unknown(value){value}
            let dynamic=unknown(s);
            try {dynamic.slice_bytes(2..4);} catch e {caught+=1;}
            try {dynamic.slice_bytes(1..2);} catch e {caught+=1;}
            try {dynamic.slice_bytes(0..13);} catch e {caught+=1;}
            try {dynamic.slice_scalars(0..7);} catch e {caught+=1;}
            try {dynamic.slice_scalars(3..2);} catch e {caught+=1;}
            try {dynamic.slice_bytes(-1..0);} catch e {caught+=1;}
            try {dynamic.slice_scalars(0..=6);} catch e {caught+=1;}
            try {dynamic.starts_with(null);} catch e {caught+=1;}
            try {dynamic.join(["a",1]);} catch e {caught+=1;}
            try {dynamic.join(null);} catch e {caught+=1;}
            try {dynamic.starts_with(suffix:"A");} catch e {caught+=1;}
            try {dynamic.join();} catch e {caught+=1;}
            try {dynamic.starts_with("A",prefix:"A");} catch e {caught+=1;}
            try {dynamic.find(null);} catch e {caught+=1;}
            try {dynamic.contains(1);} catch e {caught+=1;}
            let split = unknown(s.split);
            try { split(null); } catch e { caught+=1; }
            if caught==16 && s=="A中🙂é\0" {42} else {0}
        }"#,
            42,
        ),
    ] {
        assert_source_result(source, expected);
    }
}

#[test]
fn collection_mutation_spreads_and_tuple_contracts() {
    for (source, expected) in [
        (
            r#"fn main() {
            let shared={n:1}; let a=[shared,2,3]; let alias=a;
            if a.insert(value:4,index:1)!=a {throw "identity";}
            if a.remove(index:2)!=2 || a.top()!=3 {throw "remove";}
            a.resize(value:shared,length:5); a[3].n=9;
            if a[4].n!=9 || alias[0].n!=9 {throw "sharing";}
            a.reverse(); a.swap(b:4,a:0);
            let copy=a.slice(range:1..=3);
            a.clear();
            if alias.len()!=0 || copy.len()!=3 || copy[0].n!=9 || copy[1]!=3 || copy[2]!=4 {throw "slice/clear";}
            a.extend((1,2)); a.extend(items:a); a.resize(length:6);
            if a.len()!=6 || a[2]!=1 || a[3]!=2 || a[4]!=null || a[5]!=null {throw "extend/resize";}
            let grown = a.resize(length:181, value:shared);
            if grown!=a || alias.len()!=181 || a[5]!=null {throw "resize commit";}
            for i in 6..181 {
                if a[i]!=shared {throw "resize fill";}
            }
            a.resize(6);
            if (1,2,3).slice(1..3)!=(2,3) || ().slice(0..0)!=() {throw "tuple slice";}
            let t={x:shared,y:2}; let keys=t.keys(); let values=t.values(); let entries=t.entries();
            if keys[0]!="x" || keys[1]!="y" || values[0]!=shared || entries[0]!=("x",shared) {throw "own fields";}
            if t.clear()!=t || t.len()!=0 || entries.len()!=2 {throw "dict clear";}
            42
        }"#,
            42,
        ),
        (
            r#"fn main() {
            let a=[1,2]; let mut caught=0; let mut evaluated=0;
            fn unknown(value){value}
            let dynamic=unknown(a);
            fn effect(){evaluated+=1; 9}
            try {dynamic.insert(0,index:effect(),value:3);} catch e {caught+=1;}
            try {dynamic.insert(value:3);} catch e {caught+=1;}
            try {dynamic.resize(length:3,unknown:effect());} catch e {caught+=1;}
            try {dynamic.insert(index:3,value:0);} catch e {caught+=1;}
            try {dynamic.remove(-1);} catch e {caught+=1;}
            try {dynamic.slice(0..3);} catch e {caught+=1;}
            try {dynamic.slice(1..0);} catch e {caught+=1;}
            try {dynamic.extend(null);} catch e {caught+=1;}
            try {[].top();} catch e {caught+=1;}
            try {dynamic.swap(0,7);} catch e {caught+=1;}
            if caught==10 && evaluated==2 && a.len()==2 && a[0]==1 && a[1]==2 {42} else {0}
        }"#,
            42,
        ),
        (
            "fn main() { let inner={n:1}; let a=[inner,2]; fn change(){a[0]=null; a[1]=9; inner.n=5; 7} let b=[0,...a,change(),...(8,9),null,...[]]; if b[1]==inner && b[1].n==5 && b[2]==2 && b[3]==7 && b[4]==8 && b[5]==9 && b[6]==null && b.len()==7 {42} else {0} }",
            42,
        ),
        (
            "fn main() { let inner={n:1}; let a={x:inner,y:2,[null]:3}; fn change(){a.x=null; a.y=9; inner.n=5; 7} let b={head:0,...a,z:change(),y:8,...{tail:9},...{}}; if b.x==inner && b.x.n==5 && b.y==8 && b.z==7 && b[null]==3 && b.tail==9 && b.len()==6 {42} else {0} }",
            42,
        ),
        (
            "fn main() { let mut n=0; fn side(){n+=1; 0} try { let t={[[]]:side(),...{x:1},last:side()}; } catch e {n+=10;} try { let a=[...null,side()]; } catch e {n+=100;} try { let t={...[],last:side()}; } catch e {n+=1000;} n }",
            1112,
        ),
        (
            "fn main() { fn f(){try { let t={...{x:1},tail:if true {return 42;} else {0}}; } finally { let x=[...[]]; } 0} f() }",
            42,
        ),
        (
            "fn main() { let a=[]; for i in 0..513 { a.append(i); } let b=[...a]; a[0]=9; if b[0]==0 && b[512]==512 && b.len()==513 {42} else {0} }",
            42,
        ),
        (
            "fn main() { fn f(v:(int,string)|null=(41,\"x\"))->(int,string) { if v is null { (0,\"\") } else { v } } let value=f(); if value is (int,string) { value[0]+1 } else { 0 } }",
            42,
        ),
        (
            "let mut global:(int,string)=(1,\"old\"); fn main() { let mut pair:(int,string)=(2,\"local\"); let mut errors=0; fn replace(v) { pair=v; } fn ret(v)->(int,string) { v } fn arg(v:(int,string)) { v } let bad:any=(9,null); try { global=bad; } catch e { errors+=1; } try { replace(bad); } catch e { errors+=1; } try { ret(bad); } catch e { errors+=1; } try { arg(bad); } catch e { errors+=1; } try { let value:(int,string)=bad; } catch e { errors+=1; } replace((7,\"ok\")); global=(30,\"ok\"); global[0]+pair[0]+errors }",
            42,
        ),
        (
            "fn main() { let a=(((1,\"x\"),),true); if a is (((int,string),),bool) && !(a is (((int,int),),bool)) && !((1,2,3) is (int,int)) && ((1,2) is (null|(int,int))) && (() is ()) {42} else {0} }",
            42,
        ),
    ] {
        assert_source_result(source, expected);
    }
}

#[test]
fn dictionary_index_growth_waits_for_the_full_allocation_budget() {
    with_source_vm("fn main(d) { d[7] = 42; d[7] }", |vm, entry, _| {
        let dict = vm.heap_mut().alloc_dict().unwrap();
        for i in 0..7 {
            vm.heap_mut()
                .dict_store(dict, i, Value::int(i.into()), Value::NULL)
                .unwrap();
        }
        let task = vm
            .start(entry, &[dict], RootOwner(1), bc::Context::Ordinary)
            .unwrap();
        let before = vm.heap().stats().payload_bytes;
        let mut budget = SliceBudget {
            allocation_bytes: 0,
            ..Default::default()
        };
        let RunOutcome::BudgetYield(usage) = vm.run_slice(task, budget, || 0).unwrap() else {
            panic!("insertion must wait for the new index");
        };
        assert_eq!(vm.heap().dict_len(dict).unwrap(), 7);
        assert_eq!(vm.heap().stats().payload_bytes, before);
        budget.allocation_bytes = usage.required_allocation;
        let RunOutcome::Returned(id) = vm.run_slice(task, budget, || 0).unwrap() else {
            panic!("the advertised allocation must cover insertion");
        };
        assert_eq!(vm.delivery_value(id).unwrap().as_int(), Some(42));
        assert_eq!(
            vm.heap().stats().payload_bytes - before,
            budget.allocation_bytes
        );
        vm.discard_delivery(id).unwrap();
    });
}

#[test]
fn ranges_dicts_and_control_flow() {
    for (source, expected) in [
        (
            "fn main() { let mut total=0; for i in 9223372036854775806..=9223372036854775807 { total+=1; } total }",
            2,
        ),
        (
            "fn main() { let mut total=0; for i in 5..3 { total+=1; } for i in 0..9223372036854775807 { total+=i; if i==3 { break; } } total }",
            6,
        ),
        (
            r#"fn main() {
                let mut bound = -2;
                fn upper() { bound = 100; 1 }
                let mut sum = 0;
                for n in bound..upper() { sum += n + 127; }
                if bound != 100 || sum != 378 || 3.5 + 1 != 4.5 { throw "range"; }
                let min = -32768;
                if min + 32768 == 0 && min < -128 && min + -128 == -32896 { 42 } else { 0 }
            }"#,
            42,
        ),
        (
            r#"fn step(d) {
                d.x = d.x + 1;
                d.run(d.x)
            }
            fn main() {
                let a = {x: 1, run: |x| x + 10};
                let b = {run: |x| x + 20, x: 3};
                if step(a) != 12 || step(b) != 24 || step(a) != 13 { throw "lookup"; }
                a.clear();
                a.run = |x| x + 30;
                a.x = 3;
                fn replace() { a.run = |x| x + 40; 5 }
                if a.run(replace()) != 35 || step(b) != 25 { throw "order"; }
                step(a)
            }"#,
            44,
        ),
        (
            "fn main() { let mut a=[1,2]; let append=a.append; let pop=a.pop; a=[]; append(...[3,4]); pop()*10+pop() }",
            43,
        ),
        (
            "fn main() { let t={len:||42, value:null}; if t.has_own(\"value\") && !t.has_own(\"missing\") { t.len() } else { 0 } }",
            42,
        ),
        (
            r#"fn main() {
                let value={n:42};
                let t={nil:null, off:false, zero:0, value:value, [null]:7, [(1,"x")]:9};
                if t.get("nil",1)!=null || t.get("off",true)!=false || t.get("zero",1)!=0 {throw "present values";}
                if t.get("absent")!=null || t.get("get",default:3)!=3 {throw "missing slots";}
                if t.get("value")!=value || t.get("absent",default:value)!=value {throw "identity";}
                if t.get(null)!=7 || t.get((1.0,"x"))!=9 || t.len()!=6 {throw "keys/read only";}
                42
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let mut t={n:42}; let get=t.get; t={n:0};
                let mut evaluated=0;
                fn fallback(){evaluated+=1; ({n:42})}
                if get(default:fallback(),key:"n")!=42 || evaluated!=1 {throw "bound receiver/evaluation";}
                if get(...["absent",fallback()]).n!=42 || evaluated!=2 {throw "packed argument roots";}
                if get("absent",default:{n:42}).n!=42 {throw "argument roots";}
                let own={get:|key,default| key+default};
                own.get(40,default:2)
            }"#,
            42,
        ),
        (
            r#"fn main() {
                let t={}; let mut caught=0;
                try {t.get([]);} catch e {caught+=1;}
                try {t.get((1,{}));} catch e {caught+=1;}
                try {t["absent"];} catch e {caught+=1;}
                try {t.get();} catch e {caught+=1;}
                try {t.get("absent",key:"again");} catch e {caught+=1;}
                try {t.get("absent",unknown:1);} catch e {caught+=1;}
                if caught==6 && t.get("absent",42)==42 && t.len()==0 {42} else {0}
            }"#,
            42,
        ),
        (
            r#"fn main() { let mut n=0; fn bump() { n+=1; n } let s=f"中{bump()}🙂{f"[{bump()}]"}{{字}}"; if s=="中1🙂[2]{字}" {n} else {0} }"#,
            2,
        ),
        (
            r#"fn main() { try { [].pop(); } catch e { return 42; } 0 }"#,
            42,
        ),
        ("fn main() { 6 * 7 }", 42),
        (
            "fn main() { let mut n=0; fn add() { n+=1; n } add(); add(); n }",
            2,
        ),
        ("fn main() { fn f(a, b=a+1) { b } f(41) }", 42),
        (
            "let mut n=0; fn main() { try { try { throw 7; } catch e { n=e; } finally { n+=10; } } finally { n+=100; } n }",
            117,
        ),
        (
            "fn main() { let mut a=[1,2]; let old=a; fn replace() { a=[9]; a[0] } old[0]=replace(); old[0]*10+a[0] }",
            99,
        ),
        ("fn main() { let t={x:2}; t.x+=3; t[\"x\"] }", 5),
        (
            "fn main() { let mut n=0; fn side() { n+=1; 0 } let absent=null; let result=absent?.x[side()]; n }",
            0,
        ),
        (
            "fn main() { fn f(a,...rest) { a+rest[0]+rest[1] } let values=[1,2]; f(...values,3) }",
            6,
        ),
        (
            "fn main() { fn f(...rest) { rest } let first=f(1); let second=f(2); first[0]=9; second[0] }",
            2,
        ),
        ("fn main() { let mut n=0; while n<3 { n+=1; } n }", 3),
        ("fn main() { let mut n=0; null?() { n+=1; }; n }", 0),
        (
            "fn main() { let mut n=0; for value in [1,2,3,4] { if value==2 { continue; } n+=value; if value==3 { break; } } n }",
            4,
        ),
        (
            "fn main() { let callbacks=[null,null,null]; let mut i=0; for value in (1,2,3) { callbacks[i]=||value; i+=1; } callbacks[0]()*100+callbacks[1]()*10+callbacks[2]() }",
            123,
        ),
        (
            r#"fn main() {
                let callbacks = [];
                for index, value in 7..=10 {
                    if value == 8 { continue; }
                    callbacks.append(|| (index, value));
                    if value == 9 { break; }
                }
                if callbacks.len() == 2 && callbacks[0]() == (0, 7)
                    && callbacks[1]() == (2, 9) { 42 } else { 0 }
            }"#,
            42,
        ),
    ] {
        assert_source_result(source, expected);
    }
}

#[test]
fn long_strings_and_expression_chains() {
    let text = "中文🙂".repeat(1100);
    let long_text = format!(
        r#"fn main() {{
        let mut value = "{text}";
        value += value;
        if value == "{text}{text}" {{ 42 }} else {{ 0 }}
    }}"#
    );
    let long_sum = format!("fn main() {{ {} }}", vec!["1"; 256].join("+"));
    let long_members = format!(
        "fn main() {{ let x={{next:null,result:42}}; x.next=x; x{}.result + x?.next{}.result }}",
        ".next".repeat(256),
        ".next".repeat(255)
    );
    assert_source_result(&long_text, 42);
    assert_source_result(&long_sum, 256);
    assert_source_result(&long_members, 84);
}

#[test]
fn trailing_children_collect_composable_hosts_in_order() {
    let nested_children = format!(
        "fn main(node) {{ fn wrap(children=[]) {{ children[0] }} let out={}node;{} if out==node {{42}} else {{0}} }}",
        "wrap() {".repeat(24),
        "};".repeat(24)
    );
    for (source, expected) in [
        (nested_children.as_str(), 42),
        (
            r#"fn main(node) {
                fn children(children=[]){children}
                let nodes=children() {
                    match "a" {"a"=>node, _=>null};
                    match 2 {1=>null, 2=>{node; node;}, _=>null};
                    match true {true=>match null {null=>node, _=>null}, _=>null};
                };
                if nodes.len()==4 && nodes[0]==node && nodes[3]==node {42} else {0}
            }"#,
            42,
        ),
        (
            r#"fn main(node) {
            fn collect(children=[]) { children }
            fn helper() { node.x+=1; node; }
            fn wrap(value=null, children=[]) { children[0] }
            let children=collect() {
                let ignored=helper();
                node.x=10;
                null;
                for value in [1,2,3] { if (if true { value!=2 } else { false }) { node; } }
                wrap(if true { "argument value" } else { "other" }) { node; };
                { node; }
                node
            };
            children[0]["x"]+=7;
            if children[4]==node { node.x } else { 0 }
        }"#,
            17,
        ),
    ] {
        with_source_vm(source, |vm, entry, tiny| {
            let heap = vm.heap_mut();
            let fields = heap.alloc_dict().unwrap();
            let name = heap.alloc_string("x").unwrap();
            heap.dict_store(fields, 0, name, Value::int(0)).unwrap();
            let node = heap.alloc_composable_host(fields, &[], None).unwrap();
            let task = vm
                .start(entry, &[node], RootOwner(1), bc::Context::Ordinary)
                .unwrap();
            assert_eq!(
                finish(vm, task, tiny).as_int(),
                Some(expected),
                "{source}, tiny={tiny}"
            );
        });
    }
}

#[test]
fn retained_methods_reuse_the_receiver_and_binding() {
    for annotation in ["", ":fn(int)->int"] {
        let source = format!(
            r#"class Counter {{
                let mut value:int=0;
                fn increment(self,step:int)->int {{ self.value+=step; self.value }}
            }}
            let counter=Counter();
            let increment{annotation}=counter.increment;
            fn main(n) {{ while counter.value < n {{ increment(1); }} counter.value }}"#
        );
        with_source_vm(&source, |vm, main, tiny| {
            let n = if tiny { 42 } else { 10_000 };
            let before = vm.heap().stats().payload_bytes;
            let task = vm
                .start(main, &[Value::int(n)], RootOwner(1), bc::Context::Ordinary)
                .unwrap();
            assert_eq!(finish(vm, task, tiny).as_int(), Some(n));
            if !tiny {
                assert_eq!(vm.heap().stats().payload_bytes, before);
            }
        });
    }
}

#[test]
fn large_constant_containers_are_fresh_on_every_execution() {
    let values = (0..768)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let fields = (0..768)
        .map(|i| format!("f{i}:({i})"))
        .collect::<Vec<_>>()
        .join(",");
    assert_source_result(
        &format!(
            r#"
        fn make() {{ ([{values}], {{ {fields} }}) }}
        fn main() {{
            let (a, d) = make(); a[767] = 0; d.f767 = 0;
            let (b, e) = make();
            if b[767] == 767 && e.f767 == 767 && a[767] == 0 && d.f767 == 0 {{ 42 }} else {{ 0 }}
        }}
    "#
        ),
        42,
    );
}

#[test]
fn defaults_and_optional_calls_keep_side_effects_in_source_order() {
    assert_source_result(
        r#"
        fn main() {
            let mut calls = 0;
            fn tick() { calls+=1; calls }
            fn defaulted(a=tick(), b=tick()) { (a,b) }
            fn read(a) { a?.b?[tick()]?(tick()).value ?? 0 }
            if read(null) != 0 || read({b:null}) != 0 || calls != 0 { throw "guard"; }
            let (first, second) = defaulted(null);
            if first != null || second != 1 { throw "provided null"; }
            let (x,y) = defaulted();
            if x != 2 || y != 3 { throw "order"; }
            let fields = {x:1, y:0, x:42};
            if fields.x != 42 { throw "overwrite"; }
            read({b:[null,null,null,null,|value| { {value:value+37} }]})
        }
    "#,
        42,
    );
}

#[test]
fn range_iteration_sums_all_values() {
    assert_source_result(
        "fn main() { let mut total=0; for i in 0..1024 { total+=i; } total }",
        523_776,
    );
}

#[test]
fn interpolation_preserves_repeated_unicode_fragments() {
    let fragment = "中文🙂".repeat(100);
    for parts in [1, 32, 128] {
        let source = format!(
            "fn main() {{ let fragment=\"{fragment}\"; let value=f\"{}\"; if value==\"{}\" {{42}} else {{0}} }}",
            "{fragment}".repeat(parts),
            fragment.repeat(parts),
        );
        assert_source_result(&source, 42);
    }
}

#[test]
fn unicode_slices_match_byte_and_scalar_offsets() {
    for padding in 1021..=1025 {
        let text = format!("{}中🙂é👩‍🚀{}", "x".repeat(padding), "尾".repeat(700));
        let head: String = text.chars().take(padding + 6).collect();
        let tail: String = text.chars().skip(padding + 3).collect();
        let slice: String = text.chars().skip(padding).take(8).collect();
        let without_head = text.strip_prefix(&head).unwrap();
        let without_tail = text.strip_suffix(&tail).unwrap();
        let source = format!(
            r#"fn main() {{
            let s="{text}";
            if match s {{"{text}x"=>0, "{text}"=>42, _=>0}} !=42 {{throw "long match";}}
            if s.byte_len()!={} || s.scalar_count()!={} {{throw "long count";}}
            if s.slice_scalars({padding}..{})!="{slice}" {{throw "long scalar slice";}}
            if s.slice_bytes({padding}..{})!="{slice}" {{throw "long byte slice";}}
            if !s.starts_with("{head}") || !s.ends_with("{tail}") {{throw "long comparison";}}
            if s.strip_prefix("{head}") != "{without_head}" || s.strip_suffix("{tail}") != "{without_tail}" {{
                throw "long strip";
            }}
            if s.ends_with("x{tail}") || s.starts_with("{head}x") {{throw "long mismatch";}}
            let parts=[]; for n in 0..32 {{parts.append(s);}}
            let joined=" · ".join(parts);
            if joined.byte_len()!=s.byte_len()*32+4*31 || joined.scalar_count()!=s.scalar_count()*32+3*31 {{throw "long join";}}
            42
        }}"#,
            text.len(),
            text.chars().count(),
            padding + 8,
            padding + slice.len()
        );
        assert_source_result(&source, 42);
    }
}

#[test]
fn literal_search_split_and_replace_match_rust_strings() {
    let long_separator = format!("{}b", "a".repeat(1030));
    let repetitive = format!("{}b尾{}b", "a".repeat(4100), "a".repeat(1030));
    let crossing = format!("{}中文🙂尾中文🙂", "x".repeat(1023));
    for (text, separator) in [
        ("characters/sayori.chr", "/"),
        ("/a//b/", "/"),
        ("aaaaa", "aa"),
        ("", "/"),
        ("", ""),
        ("中🙂é", ""),
        ("abc", "longer"),
        (crossing.as_str(), "中文🙂"),
        (repetitive.as_str(), "b"),
        (repetitive.as_str(), long_separator.as_str()),
    ] {
        let expected: Vec<_> = text.split(separator).collect();
        let first = text.find(separator);
        let scalar_index = first.map_or_else(
            || "null".to_owned(),
            |byte| text[..byte].chars().count().to_string(),
        );
        let checks = expected
            .iter()
            .enumerate()
            .map(|(i, value)| format!("parts[{i}]!={value:?}"))
            .collect::<Vec<_>>()
            .join(" || ");
        let source = format!(
            r#"fn main() {{
            let source = {text:?};
            let split=source.split;
            let parts=split(separator:{separator:?});
            if parts.len()!={} || {checks} {{throw "split result";}}
            if {separator:?}.join(parts)!={text:?} {{throw "split/join";}}
            let find = source.find;
            if source.contains(pattern: {separator:?}) != {} || find({separator:?}) != {scalar_index} {{
                throw "substring result";
            }}
            parts.append("mutable result");
            42
        }}"#,
            expected.len(),
            first.is_some()
        );
        assert_source_result(&source, 42);
    }

    let long_replacement = "界".repeat(900);
    for (text, pattern, replacement) in [
        ("aaaaa", "aa", "中"),
        ("", "", "🙂"),
        ("中🙂é", "", "|"),
        ("abc", "longer", ""),
        (crossing.as_str(), "中文🙂", long_replacement.as_str()),
        (repetitive.as_str(), long_separator.as_str(), "替"),
    ] {
        let expected = text.replace(pattern, replacement);
        let source = format!(
            r#"fn main() {{
            let substitute = {text:?}.replace;
            if substitute(pattern: {pattern:?}, replacement: {replacement:?}) != {expected:?} {{
                throw "replace result";
            }}
            42
        }}"#
        );
        assert_source_result(&source, 42);
    }
}
