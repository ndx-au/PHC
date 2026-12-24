//! Bounded P29 replay. No production dispatch depends on this module.
use crate::{
    PhpObject, RequestIsolate, ScriptCache, VarSlot, arena::PropertyValue, core_registry,
    layout::ClassLayout,
};
use phc_syntax::BinaryOp::{self, Add, Div, Sub};
use phc_value::{PhpArray, PhpString, PhpValue as V};
use std::{hint::black_box, sync::Arc, time::Instant};

#[derive(Clone, Copy)]
enum Code {
    Literal,
    Load,
    Store,
    Math(BinaryOp),
    Loop,
    Small,
    Call,
    Return,
    New,
    Get,
    Set,
    Cow,
}
use Code::*;
type Args = [u16; 3];
type Source = Vec<Vec<(Code, Args)>>;
struct VmFrame {
    function: usize,
    pc: usize,
    base: usize,
    return_slot: usize,
}
const LOCALS: usize = 5;
fn compile<const N: usize>(src: &Source) -> Vec<Vec<(Code, [u16; N])>> {
    src.iter()
        .map(|body| {
            let mut out: Vec<(Code, [u16; N])> = Vec::new();
            let mut labels = Vec::new();
            let mut emit = |code, args: Args| out.push((code, args[..N].try_into().unwrap()));
            let mut pc = 0;
            for &(code, [d, a, b]) in body {
                labels.push(pc);
                assert!((d as usize) < LOCALS);
                match code {
                    Math(_) => {
                        assert!((a as usize) < LOCALS && (b as usize) < LOCALS);
                        if N == 2 {
                            emit(Load, [a, 0, 0]);
                            emit(Load, [b, 0, 0]);
                            emit(code, [0; 3]);
                            emit(Store, [d, 0, 0]);
                            pc += 4;
                            continue;
                        }
                    }
                    Call => assert!((a as usize) < src.len()),
                    Load | Store => unreachable!(),
                    _ => {}
                }
                emit(code, [d, a, b]);
                pc += 1;
            }
            assert!(matches!(body.last().unwrap().0, Return));
            // All branch destinations are statement boundaries at depth zero.
            let mut depth = 0;
            for (op, args) in &mut out {
                match op {
                    Small | Loop => args[1] = labels[args[1] as usize],
                    Load => depth += 1,
                    Math(_) if N == 2 => {
                        assert_eq!(depth, 2);
                        depth -= 1;
                    }
                    Store => {
                        assert_eq!(depth, 1);
                        depth -= 1;
                    }
                    _ => assert_eq!(depth, 0),
                }
            }
            out
        })
        .collect()
}
fn run<const N: usize>(
    iso: &mut RequestIsolate,
    layout: &Arc<ClassLayout>,
    code: &[Vec<(Code, [u16; N])>],
    input: i64,
) -> (V, usize, usize) {
    let width = LOCALS + if N == 2 { 2 } else { 0 };
    let mut slots = Vec::with_capacity(width * 32);
    slots.resize(width, V::Null);
    slots[0] = V::Int(input);
    let mut frames = Vec::with_capacity(32);
    frames.push(VmFrame {
        function: 0,
        pc: 0,
        base: 0,
        return_slot: 0,
    });
    let mut receiver = None::<PhpObject>;
    let mut count = 0;
    let mut peak = 1;
    let mut budget = 2_000_000;
    let mut sp = LOCALS;
    loop {
        let f = frames.last_mut().unwrap();
        let (op, args) = code[f.function][f.pc];
        f.pc += 1;
        count += 1;
        let s = &mut slots[f.base..];
        let d = args[0] as usize;
        let a = args[1] as usize;
        match op {
            Literal => s[d] = V::Int(a as i64),
            Load => {
                s[sp] = s[d].clone();
                sp += 1;
            }
            Store => {
                sp -= 1;
                s[d] = std::mem::replace(&mut s[sp], V::Null);
            }
            Math(kind) => {
                let (dst, x, y) = if N == 2 {
                    sp -= 1;
                    (sp - 1, sp - 1, sp)
                } else {
                    (d, a, args[2] as usize)
                };
                s[dst] = iso.arith(kind, &s[x], &s[y]).unwrap();
            }
            Small => {
                if s[d].to_int() < 2 {
                    f.pc = a
                }
            }
            Loop => {
                s[d] = iso.arith(Sub, &s[d], &V::Int(1)).unwrap();
                if s[d].is_truthy() {
                    budget -= 1;
                    assert!(budget > 0);
                    f.pc = a;
                }
            }
            Call => {
                budget -= 1;
                assert!(budget > 0);
                let arg = s[d].clone();
                let base = slots.len();
                slots.resize(base + width, V::Null);
                slots[base] = arg;
                let return_slot = f.base + d;
                frames.push(VmFrame {
                    function: a,
                    pc: 0,
                    base,
                    return_slot,
                });
                peak = peak.max(frames.len());
            }
            Return => {
                let value = std::mem::replace(&mut s[d], V::Null);
                let frame = frames.pop().unwrap();
                if frames.is_empty() {
                    return (
                        value,
                        count,
                        peak * (size_of::<VmFrame>() + width * size_of::<V>()),
                    );
                }
                slots.truncate(frame.base);
                slots[frame.return_slot] = value;
            }
            New => {
                receiver = Some(PhpObject::linked(
                    layout.clone(),
                    Box::new([PropertyValue::Present(VarSlot::Value(V::Int(0)))]),
                ))
            }
            Get => s[d] = receiver.as_ref().unwrap().value("x").unwrap().clone(),
            Set => *receiver.as_mut().unwrap().value_mut("x").unwrap() = s[d].clone(),
            Cow => {
                let mut arr = PhpArray::from_vec(vec![s[d].clone()]);
                let n = arr.get_int(0).unwrap().clone();
                arr.insert("key", V::String(PhpString::from_str("short")));
                let original = V::from_array(arr);
                let mut copy = original.clone();
                let mixed = copy.as_array_mut().unwrap();
                let V::String(mut text) = mixed.get_str("key").unwrap().clone() else {
                    unreachable!()
                };
                text.push_bytes(b"-suffix");
                mixed.insert("key", V::String(text));
                black_box((original, copy));
                s[d] = n;
            }
        }
    }
}
fn median(mut samples: Vec<f64>) -> f64 {
    samples.sort_by(f64::total_cmp);
    (samples[5] + samples[6]) / 2.
}
#[test]
#[ignore = "release timing experiment"]
fn compare_encodings() {
    let mut iso = RequestIsolate::new(Arc::new(core_registry()), ScriptCache::new());
    iso.execute_source(
        "<?php class Counter {public int $x=0; function step(int $n):int{return $this->x+=$n;}}",
        None,
    );
    let layout = iso.classes["counter"].layout.clone().unwrap();
    assert!(iso.arith(Div, &V::Int(1), &V::Int(0)).is_err());
    assert!(matches!(
        iso.arith(Add, &V::Int(i64::MAX), &V::Int(1)),
        Ok(V::Float(_))
    ));
    for (name, n, src) in [
        (
            "untyped_loop",
            150000,
            vec![vec![
                (Literal, [1, 0, 0]),
                (Literal, [2, 2, 0]),
                (Math(Add), [1, 1, 0]),
                (Small, [0, 5, 0]),
                (Math(Div), [3, 0, 2]),
                (Loop, [0, 2, 0]),
                (Return, [1, 0, 0]),
            ]],
        ),
        (
            "typed_oop",
            80000,
            vec![
                vec![
                    (New, [0; 3]),
                    (Literal, [1, 1, 0]),
                    (Call, [1, 1, 0]),
                    (Loop, [0, 1, 0]),
                    (Return, [1, 0, 0]),
                ],
                vec![
                    (Get, [1, 0, 0]),
                    (Math(Add), [0, 1, 0]),
                    (Set, [0; 3]),
                    (Return, [0; 3]),
                ],
            ],
        ),
        (
            "cow_array_str",
            30000,
            vec![vec![
                (Literal, [1, 0, 0]),
                (Cow, [0; 3]),
                (Math(Add), [1, 1, 0]),
                (Loop, [0, 1, 0]),
                (Return, [1, 0, 0]),
            ]],
        ),
        (
            "call_recursion",
            23,
            vec![vec![
                (Small, [0, 7, 0]),
                (Literal, [1, 1, 0]),
                (Math(Sub), [2, 0, 1]),
                (Math(Sub), [3, 2, 1]),
                (Call, [2, 0, 0]),
                (Call, [3, 0, 0]),
                (Math(Add), [0, 2, 3]),
                (Return, [0; 3]),
            ]],
        ),
    ] {
        let mut times = [vec![], vec![]];
        let mut builds = [vec![], vec![]];
        for pair in 0..=12 {
            let mut results = vec![];
            for i in [pair % 2, 1 - pair % 2] {
                macro_rules! sample {
                    ($width:literal) => {{
                        let start = Instant::now();
                        for _ in 0..2000 {
                            black_box(compile::<$width>(black_box(&src)));
                        }
                        let build = start.elapsed().as_secs_f64() * 500.;
                        let code = compile::<$width>(&src);
                        let start = Instant::now();
                        let (value, steps, peak) = run(&mut iso, &layout, &code, n);
                        let time = start.elapsed().as_secs_f64() * 1000.;
                        results.push(value);
                        if pair == 0 {
                            let bytes: Vec<_> = code.iter().map(|c| size_of_val(&c[..])).collect();
                            let ram = code.capacity() * size_of_val(&code[0])
                                + code
                                    .iter()
                                    .map(|c| c.capacity() * size_of_val(&c[0]))
                                    .sum::<usize>();
                            println!("{name} {i}: {steps} {bytes:?} {peak} {ram}");
                        } else {
                            times[i].push(time);
                            builds[i].push(build);
                        }
                    }};
                }
                if i == 0 { sample!(2) } else { sample!(3) }
            }
            assert_eq!(results[0], results[1]);
        }
        let delta: Vec<_> = times[1]
            .iter()
            .zip(&times[0])
            .map(|(r, s)| 100. * (r / s - 1.))
            .collect();
        println!(
            "{name} ms {:?} us {:?} delta {:.1?} median {:.1}",
            times.map(median),
            builds.map(median),
            delta,
            median(delta.clone())
        );
    }
}
