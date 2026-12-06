//! Release benchmark and memory profiler for bluearchive-rio recognition, GPU diff/face
//! compute, overlay drawing, and GPUI window tab navigation.
//!
//! Run from the repository root:
//!   cargo run --release --example bench
//!   cargo run --release --example bench -- --memory
//!   cargo run --release --example bench -- --gui-memory

use std::{
    path::Path,
    time::{Duration, Instant},
};

use bluearchive_rio::{
    guide::{Mark, Shape, Way, Words},
    history::Reader,
    overlay,
    standby::Sight,
};
use image::RgbImage;

#[cfg(windows)]
mod mem {
    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCountersEx {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
        private_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> *mut core::ffi::c_void;
        fn K32GetProcessMemoryInfo(
            process: *mut core::ffi::c_void,
            ppsmem_counters: *mut ProcessMemoryCountersEx,
            cb: u32,
        ) -> i32;
    }

    #[derive(Clone, Copy, Debug)]
    pub struct MemSample {
        pub ws_bytes: usize,
        pub private_bytes: usize,
        pub peak_ws_bytes: usize,
    }

    pub fn sample() -> MemSample {
        let mut info = ProcessMemoryCountersEx {
            cb: size_of::<ProcessMemoryCountersEx>() as u32,
            ..Default::default()
        };
        // SAFETY: `info` is valid for writes of `cb` bytes and `GetCurrentProcess` returns a pseudo-handle.
        let ok = unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &raw mut info, info.cb) };
        assert!(ok != 0, "K32GetProcessMemoryInfo failed");
        MemSample {
            ws_bytes: info.working_set_size,
            private_bytes: info.private_usage,
            peak_ws_bytes: info.peak_working_set_size,
        }
    }

    pub fn report(label: &str) -> MemSample {
        let m = sample();
        println!(
            "  {label:<44} WS={:>7.2} MB  Private={:>7.2} MB  PeakWS={:>7.2} MB",
            m.ws_bytes as f64 / (1024.0 * 1024.0),
            m.private_bytes as f64 / (1024.0 * 1024.0),
            m.peak_ws_bytes as f64 / (1024.0 * 1024.0),
        );
        m
    }
}

#[cfg(not(windows))]
mod mem {
    #[derive(Clone, Copy, Debug)]
    pub struct MemSample {
        pub ws_bytes: usize,
        pub private_bytes: usize,
        pub peak_ws_bytes: usize,
    }

    pub fn report(label: &str) -> MemSample {
        println!("  {label:<44} (OS memory counters available on Windows)");
        MemSample {
            ws_bytes: 0,
            private_bytes: 0,
            peak_ws_bytes: 0,
        }
    }
}

fn load_fixture(name: &str) -> Option<RgbImage> {
    let path = format!("tests/fixtures/{name}.png");
    if !Path::new(&path).exists() {
        return None;
    }
    Some(
        image::open(&path)
            .unwrap_or_else(|e| panic!("failed to open {path}: {e}"))
            .to_rgb8(),
    )
}

fn bench<F: FnMut()>(name: &str, warmup: usize, iters: usize, mut f: F) -> Duration {
    for _ in 0..warmup {
        f();
    }
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let avg = start.elapsed() / iters as u32;
    println!(
        "  {name:<36} {:>8.3} ms  ({iters} iters)",
        avg.as_secs_f64() * 1000.0
    );
    avg
}

fn sample_marks() -> Vec<Mark> {
    vec![
        Mark::Guess {
            student: 10005,
            middle: (365.0, 875.0),
            side: 116.0,
        },
        Mark::Guess {
            student: 10037,
            middle: (498.0, 875.0),
            side: 116.0,
        },
        Mark::Guess {
            student: 10062,
            middle: (631.0, 875.0),
            side: 116.0,
        },
        Mark::Drop((451.5, 1027.5, 628.5, 1190.5), Shape::Slanted),
        Mark::Pick((1046.0, 372.0, 1242.0, 640.0), Shape::Rounded),
        Mark::Seek {
            student: 10042,
            way: Way::Down,
            middle: (2232.0, 918.0),
        },
        Mark::Rows {
            rows: 3,
            middle: (2232.0, 918.0),
        },
        Mark::Say {
            words: Words::Kept,
            at: (1322.0, 226.0),
            tall: 56.0,
        },
    ]
}

fn run_memory_bench() {
    println!("=== bluearchive-rio memory profile (recognition + GPU + overlay) ===");
    mem::report("0. Process baseline");

    let reader = Reader::new();
    println!(
        "     Reader::heap_bytes() = {:.1} KB",
        reader.heap_bytes() as f64 / 1024.0
    );
    mem::report("1. After Reader::new()");

    let names = bluearchive_rio::name::names();
    println!(
        "     Names::heap_bytes()  = {:.1} KB",
        names.heap_bytes() as f64 / 1024.0
    );
    mem::report("2. After name::names()");

    #[cfg(windows)]
    {
        let mut gpu = reader.gpu().expect("D3D11 hardware GPU engine");
        mem::report("3. After GpuEngine::new_standalone()");

        let fixtures: Vec<(&str, RgbImage)> = [
            "history",
            "attacked",
            "list",
            "opponent",
            "formation",
            "standby",
        ]
        .into_iter()
        .filter_map(|name| load_fixture(name).map(|img| (name, img)))
        .collect();
        mem::report("4. After loading fixture PNGs (bench input)");

        let mut sight = Sight::default();
        for (name, frame) in &fixtures {
            gpu.ingest_rgb(frame).unwrap();
            match *name {
                "history" | "attacked" => {
                    let _ = reader.read_gpu(&mut gpu);
                }
                "list" => {
                    let _ = reader.list_gpu(&mut gpu);
                }
                "opponent" => {
                    let _ = reader.front_gpu(&mut gpu);
                }
                "formation" => {
                    let _ = reader.formation_gpu(&mut gpu);
                }
                "standby" => {
                    let _ = sight.read_gpu(&reader, &mut gpu);
                }
                _ => {}
            }
        }
        let (upload_b, staging_b) = gpu.retained_cpu_bytes();
        println!(
            "     GpuEngine retained: upload_rgba={:.1} KB, staging={:.1} KB",
            upload_b as f64 / 1024.0,
            staging_b as f64 / 1024.0
        );
        mem::report("5. After all 6 screens on GPU");

        let full = gpu.readback_full_rgb().unwrap();
        drop(full);
        let (upload_b, staging_b) = gpu.retained_cpu_bytes();
        println!(
            "     GpuEngine after readback_full_rgb: upload_rgba={:.1} KB, staging={:.1} KB",
            upload_b as f64 / 1024.0,
            staging_b as f64 / 1024.0
        );
        mem::report("6. After readback_full_rgb() + drop");

        // 1,000-frame continuous loop (static GPU diff + periodic recognition + overlay render)
        let mut surface = overlay::Surface::new(2370, 1333);
        let marks = sample_marks();
        let formation = fixtures
            .iter()
            .find(|(n, _)| *n == "formation")
            .map(|(_, f)| f);
        let history = fixtures
            .iter()
            .find(|(n, _)| *n == "history")
            .map(|(_, f)| f);
        if let Some(f) = formation {
            gpu.ingest_rgb(f).unwrap();
        }
        let m_start = mem::report("7a. 1000-frame loop start (frame 0)");
        for i in 1..=1000 {
            let _ = gpu.diff_resident_frames().unwrap();
            if i % 50 == 0 {
                if let Some(f) = history {
                    gpu.ingest_rgb(f).unwrap();
                    let _ = reader.read_gpu(&mut gpu);
                }
                if let Some(f) = formation {
                    gpu.ingest_rgb(f).unwrap();
                    let _ = reader.formation_gpu(&mut gpu);
                }
            }
            let _ = surface.render(&marks);
            if i == 100 || i == 500 || i == 1000 {
                mem::report(&format!("7b. 1000-frame loop (frame {i})"));
            }
        }
        let m_end = mem::sample();
        let delta_kb = (m_end.private_bytes as isize - m_start.private_bytes as isize) / 1024;
        println!("     1000-frame Private delta: {delta_kb:+} KB");
        drop(surface);
        drop(fixtures);
        mem::report("8. After dropping bench fixtures + Surface");

        // Overlay window show / hide + 120 distinct student icon cache pressure
        let students = bluearchive_rio::students();
        if let Some(mut win) = overlay::Overlay::new() {
            win.show(&marks, (-32000, -32000), (2370, 1333));
            mem::report("9a. After Overlay::show (2370x1333)");
            win.hide();
            mem::report("9b. After Overlay::hide()");

            // Stress overlay icon cache with 120 distinct students
            for chunk in students.chunks(6).take(20) {
                let batch: Vec<Mark> = chunk
                    .iter()
                    .enumerate()
                    .map(|(i, s)| Mark::Guess {
                        student: s.id,
                        middle: (365.0 + i as f32 * 133.0, 875.0),
                        side: 116.0,
                    })
                    .collect();
                win.show(&batch, (-32000, -32000), (2370, 1333));
            }
            let (ic, wd, dg) = overlay::cache_bytes();
            println!(
                "     overlay::ASSET_CACHE: icons={:.1} KB, words={:.1} KB, digits={:.1} KB",
                ic as f64 / 1024.0,
                wd as f64 / 1024.0,
                dg as f64 / 1024.0
            );
            mem::report("9c. After Overlay 120-student stress");
            win.hide();
            mem::report("9d. After Overlay::hide() (warm)");
            win.release_buffers();
            mem::report("9e. After Overlay::release_buffers()");
        }
        gpu.trim_scratch();
        mem::report("9f. After gpu.trim_scratch() (paused/idle)");
        drop(gpu);
        mem::report("9g. After drop(gpu) (game closed)");
    }
    drop(reader);
}

fn run_gui_memory_bench() {
    use std::sync::Arc;

    use bluearchive_rio::{
        app::{Core, Places},
        history::{Battle, Fighter, Party, Plate},
        opponent::Front,
        settings::Settings,
        source::Source,
        store::{Store, Who},
        tier::Tier,
        ui::{self, Sub, Tab, icons::Assets},
        watch::{Opponent, Status, Update},
    };
    use futures::channel::mpsc;
    use gpui::{App, Entity, WindowHandle};
    use image::{GrayImage, Luma};

    println!("=== bluearchive-rio GPUI window memory profile ===");
    mem::report("0. Process baseline (before GPUI)");

    let dir = std::env::temp_dir().join(format!("rio-gui-mem-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let places = Places {
        database: dir.join("rio.db"),
        settings: dir.join("settings.json"),
    };

    // Seed synthetic DB (150 battles, 40 players with 32x120 plates, 20 registrations, tiers)
    let students = bluearchive_rio::students();
    let strikers: Vec<i64> = students
        .iter()
        .filter(|s| s.squad == bluearchive_rio::Squad::Main)
        .map(|s| s.id)
        .collect();
    let specials: Vec<i64> = students
        .iter()
        .filter(|s| s.squad == bluearchive_rio::Squad::Support)
        .map(|s| s.id)
        .collect();
    let make_plate = |seed: u32| -> Plate {
        let mut img = GrayImage::new(120, 32);
        for bit in 0..16u32 {
            if (seed >> (bit % 12)) & 1 == 1 || bit == (seed % 16) {
                let x0 = 4 + bit * 7;
                for y in 4..28 {
                    for x in x0..(x0 + 3).min(120) {
                        img.put_pixel(x, y, Luma([240]));
                    }
                }
            }
        }
        Plate(img)
    };
    let store = Store::open(&places.database).unwrap();
    for i in 0..150usize {
        let atk = [
            strikers[i % strikers.len()],
            strikers[(i + 1) % strikers.len()],
            strikers[(i + 2) % strikers.len()],
            strikers[(i + 3) % strikers.len()],
            specials[i % specials.len()],
            specials[(i + 1) % specials.len()],
        ];
        let def = [
            strikers[0],
            strikers[(i + 4) % strikers.len()],
            strikers[(i + 5) % strikers.len()],
            strikers[(i + 6) % strikers.len()],
            specials[0],
            specials[1],
        ];
        let team = |ids: [i64; 6], base: u32| {
            std::array::from_fn(|k| Fighter {
                student: ids[k],
                damage: base + (i as u32) * 17 + k as u32,
            })
        };
        let battle = Battle {
            attacker: Party {
                plate: Some(make_plate(1)),
                team: team(atk, 10_000),
            },
            defender: Party {
                plate: Some(make_plate(2 + (i % 40) as u32)),
                team: team(def, 20_000),
            },
            attacker_won: i % 3 != 0,
            user_attacked: true,
        };
        let _ = store.keep(&battle).unwrap();
    }
    for i in 0..20usize {
        let atk = [
            strikers[i % 20],
            strikers[(i + 1) % 20],
            strikers[(i + 2) % 20],
            strikers[(i + 3) % 20],
            specials[i % 10],
            specials[(i + 1) % 10],
        ];
        let def = [
            strikers[0],
            strikers[(i + 4) % 20],
            strikers[(i + 5) % 20],
            strikers[(i + 6) % 20],
            specials[0],
            specials[1],
        ];
        let _ = store.register(atk, def, &Source::default()).unwrap();
    }
    for (idx, &id) in strikers.iter().take(15).enumerate() {
        let tier = Tier::ALL[idx % Tier::ALL.len()];
        store.rank(id, Some(tier)).unwrap();
    }
    for &id in strikers.iter().skip(15).take(10) {
        store.bar(id, true).unwrap();
    }
    let battles = store.battles().unwrap();
    let barred = store.barred().unwrap();
    let tiers = store.tiers().unwrap();
    let front = Front {
        first: strikers[0],
        specials: [specials[0], specials[1]],
    };
    let counsel = store.counsel(&front, Who::Untold, 1_800_000_000).unwrap();
    drop(store);

    let places_for_cleanup = dir.clone();
    gpui_platform::application()
        .with_assets(Assets)
        .run(move |cx: &mut App| {
            ui::bind_keys(cx);
            let (changed, changes) = mpsc::unbounded();
            let core = Arc::new(Core::new(places, changed));
            core.update(|s| {
                s.apply(Status::NoGame, Some(Update::Battles(battles)));
                s.apply(Status::NoGame, Some(Update::Barred(barred)));
                s.apply(Status::NoGame, Some(Update::Tiers(tiers)));
                s.apply(
                    Status::NoGame,
                    Some(Update::Opponent(Opponent {
                        front,
                        name: Some(make_plate(2)),
                        counsel,
                        held: None,
                    })),
                );
            });
            let handle: WindowHandle<ui::Rio> = ui::open(core, changes, Settings::default(), cx);
            let cleanup_dir = places_for_cleanup.clone();
            cx.spawn(async move |cx| {
                let steps: [(&str, Tab, Sub, bool); 9] = [
                    ("1. Match tab (initial)", Tab::Match, Sub::Add, false),
                    (
                        "2. History tab (150 battles)",
                        Tab::History,
                        Sub::Add,
                        false,
                    ),
                    (
                        "3. Register -> Add (strikers)",
                        Tab::Register,
                        Sub::Add,
                        false,
                    ),
                    (
                        "4. Register -> Tiers (all 281)",
                        Tab::Register,
                        Sub::Tiers,
                        false,
                    ),
                    (
                        "5. Register -> Edit (20 regs)",
                        Tab::Register,
                        Sub::Edit,
                        false,
                    ),
                    ("6. Settings page", Tab::Match, Sub::Add, true),
                    ("7. Back to Match (cycle 1)", Tab::Match, Sub::Add, false),
                    (
                        "8. Register -> Tiers (cycle 2)",
                        Tab::Register,
                        Sub::Tiers,
                        false,
                    ),
                    ("9. Back to Match (cycle 2)", Tab::Match, Sub::Add, false),
                ];
                for (label, tab, sub, settings_open) in steps {
                    cx.update(|cx| {
                        let _ = handle.update(cx, |rio: &mut ui::Rio, _, cx| {
                            rio.show_page(tab, sub, settings_open, cx);
                        });
                    });
                    // Wait for async WebP decoding & GPU atlas uploads to settle.
                    cx.background_executor()
                        .timer(Duration::from_millis(700))
                        .await;
                    mem::report(label);
                }
                cx.update(|cx| {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                    cx.quit();
                });
                let _ = std::fs::remove_dir_all(&cleanup_dir);
            })
            .detach();
            let _ = std::marker::PhantomData::<Entity<ui::Rio>>;
        });
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--memory") {
        run_memory_bench();
        return;
    }
    if args.iter().any(|a| a == "--gui-memory") {
        run_gui_memory_bench();
        return;
    }

    println!("=== bluearchive-rio release benchmark ===");
    let t0 = Instant::now();
    let reader = Reader::new();
    println!(
        "Reader::new(): {:.2} ms",
        t0.elapsed().as_secs_f64() * 1000.0
    );

    println!("\n[Overlay]");
    let marks = sample_marks();
    bench("overlay::draw (8 marks @ 2370x1333)", 3, 50, || {
        let img = overlay::draw(&marks, 2370, 1333);
        std::hint::black_box(img);
    });
    let mut surface = overlay::Surface::new(2370, 1333);
    bench("overlay::Surface (8 marks, GPU D2D)", 3, 100, || {
        std::hint::black_box(surface.render(&marks));
    });
    #[cfg(windows)]
    if let Some(mut live_overlay) = overlay::Overlay::new() {
        let mut marks_alt = marks.clone();
        if let Some(Mark::Pick(area, shape)) = marks_alt.get_mut(4) {
            *area = (area.0 + 4.0, area.1, area.2 + 4.0, area.3);
            let _ = shape;
        }
        let mut toggle = false;
        bench("overlay::Overlay::show (8m+Present)", 5, 100, || {
            toggle = !toggle;
            let frame = if toggle { &marks } else { &marks_alt };
            live_overlay.show(frame, (-32000, -32000), (2370, 1333));
        });
        live_overlay.release_buffers();
    }
    let swap_marks = vec![
        Mark::Swap(
            (367.5, 287.0, 762.0, 1059.0),
            (1197.1, 287.0, 1591.6, 1059.0),
        ),
        Mark::Note {
            words: Words::Swap,
            middle: (1185.0, 196.0),
            tall: 52.0,
        },
    ];
    bench("overlay::draw (swap @ 2370x1333)", 3, 50, || {
        let img = overlay::draw(&swap_marks, 2370, 1333);
        std::hint::black_box(img);
    });
    bench("overlay::Surface (swap, GPU D2D)", 3, 100, || {
        std::hint::black_box(surface.render(&swap_marks));
    });

    println!("\n[Screens - CPU RgbImage path]");
    if let Some(frame) = load_fixture("history") {
        assert!(reader.read(&frame).is_some());
        bench("history (2370x1333)", 2, 10, || {
            std::hint::black_box(reader.read(&frame));
        });
    } else {
        println!("  (tests/fixtures not found; skipping fixture screen benchmarks)");
    }
    if let Some(frame) = load_fixture("attacked") {
        assert!(reader.read(&frame).is_some());
        bench("history/attacked (FARTHER face)", 2, 10, || {
            std::hint::black_box(reader.read(&frame));
        });
    }
    if let Some(frame) = load_fixture("list") {
        assert!(reader.list(&frame).is_some());
        bench("list (2370x1333)", 2, 10, || {
            std::hint::black_box(reader.list(&frame));
        });
        let mut standing = bluearchive_rio::watch::Standing::default();
        let tops = [398.0, 573.0, 747.0, 922.0];
        bench("inspect_cpu list (2370x1333)", 3, 20, || {
            std::hint::black_box(bluearchive_rio::watch::inspect_cpu(
                &reader,
                &mut standing,
                &frame,
                &tops,
            ));
        });
    }
    if let Some(frame) = load_fixture("opponent") {
        assert!(reader.front(&frame).is_some());
        bench("opponent (2370x1333)", 2, 10, || {
            std::hint::black_box(reader.front(&frame));
        });
    }
    if let Some(frame) = load_fixture("formation") {
        assert!(reader.formation(&frame).is_some());
        bench("formation (2370x1333)", 2, 10, || {
            std::hint::black_box(reader.formation(&frame));
        });
    }
    if let Some(frame) = load_fixture("standby") {
        assert!(reader.standby(&frame).is_some());
        bench("standby cold (2354x1324)", 2, 10, || {
            std::hint::black_box(reader.standby(&frame));
        });
        // Breakdown of standby cold: lines() (Lanczos3 + Ink::parts) vs name::names().told()
        bench("  standby lines() x6", 2, 10, || {
            for place in 0..6 {
                std::hint::black_box(bluearchive_rio::standby::lines(&frame, place));
            }
        });
        let extracted: Vec<_> = (0..6)
            .map(|p| bluearchive_rio::standby::lines(&frame, p).unwrap())
            .collect();
        let names = bluearchive_rio::name::names();
        bench("  standby names.told() x6", 2, 10, || {
            for (place, lines) in extracted.iter().enumerate() {
                let squad = bluearchive_rio::standby::squad(place);
                std::hint::black_box(names.told(lines, squad));
            }
        });
        let mut sight = Sight::default();
        assert!(sight.read(&reader, &frame).is_some());
        bench("standby warm (Sight cached)", 5, 50, || {
            std::hint::black_box(sight.read(&reader, &frame));
        });
    }
    if let Some(frame) = load_fixture("history") {
        bench("  history digit_cells x12", 2, 10, || {
            for right in [false, true] {
                for slot in 0..6 {
                    std::hint::black_box(bluearchive_rio::history::digit_cells(
                        &frame, right, slot,
                    ));
                }
            }
        });
    }

    #[cfg(windows)]
    {
        println!("\n[Screens - GPU D3D11 resident path (zero 12.6MB readback)]");
        let t_gpu = Instant::now();
        let mut gpu = reader.gpu().expect("D3D11 hardware GPU engine");
        println!(
            "  GpuEngine::new_standalone(): {:.2} ms",
            t_gpu.elapsed().as_secs_f64() * 1000.0
        );

        if let Some(frame) = load_fixture("formation") {
            assert!(gpu.ingest_rgb(&frame).unwrap(), "first frame changed");
            assert!(
                !gpu.ingest_rgb(&frame).unwrap(),
                "identical frame detected as unchanged"
            );
            bench("GPU static-frame diff (2370x1333)", 10, 100, || {
                assert!(!gpu.diff_resident_frames().unwrap());
            });
            bench("GPU on-demand MCP readback RGB", 3, 20, || {
                let img = gpu.readback_full_rgb().unwrap().unwrap();
                std::hint::black_box(img);
            });
        }

        if let Some(frame) = load_fixture("history") {
            gpu.ingest_rgb(&frame).unwrap();
            let cpu_res = reader.read(&frame).expect("cpu history");
            let (titled, gpu_res) = reader.read_gpu(&mut gpu);
            assert!(titled);
            assert_eq!(gpu_res.as_ref(), Some(&cpu_res), "GPU == CPU on history");
            bench("GPU history (2370x1333)", 3, 20, || {
                std::hint::black_box(reader.read_gpu(&mut gpu));
            });
        }
        if let Some(frame) = load_fixture("attacked") {
            gpu.ingest_rgb(&frame).unwrap();
            let cpu_res = reader.read(&frame).expect("cpu attacked");
            let (titled, gpu_res) = reader.read_gpu(&mut gpu);
            assert!(titled);
            assert_eq!(gpu_res.as_ref(), Some(&cpu_res), "GPU == CPU on attacked");
            bench("GPU history/attacked (FARTHER)", 3, 20, || {
                std::hint::black_box(reader.read_gpu(&mut gpu));
            });
        }
        if let Some(frame) = load_fixture("list") {
            gpu.ingest_rgb(&frame).unwrap();
            let cpu_res = reader.list(&frame).expect("cpu list");
            let gpu_res = reader.list_gpu(&mut gpu).expect("gpu list");
            assert_eq!(gpu_res, cpu_res, "GPU == CPU on list");
            bench("GPU list (2370x1333)", 3, 20, || {
                std::hint::black_box(reader.list_gpu(&mut gpu));
            });
            let mut standing_gpu = bluearchive_rio::watch::Standing::default();
            let mut standing_cpu = bluearchive_rio::watch::Standing::default();
            let tops = [398.0, 573.0, 747.0, 922.0];
            let syncs_before = gpu.readback_sync_count();
            let gpu_screen =
                bluearchive_rio::watch::inspect_gpu(&reader, &mut standing_gpu, &mut gpu, &tops);
            let syncs_used = gpu.readback_sync_count() - syncs_before;
            let cpu_screen =
                bluearchive_rio::watch::inspect_cpu(&reader, &mut standing_cpu, &frame, &tops);
            assert_eq!(gpu_screen, cpu_screen, "inspect_gpu == inspect_cpu on list");
            println!("     inspect_gpu list GPU syncs: {syncs_used}");
            bench("GPU inspect_gpu list (2370x1333)", 5, 40, || {
                std::hint::black_box(bluearchive_rio::watch::inspect_gpu(
                    &reader,
                    &mut standing_gpu,
                    &mut gpu,
                    &tops,
                ));
            });
        }
        if let Some(frame) = load_fixture("opponent") {
            gpu.ingest_rgb(&frame).unwrap();
            let cpu_res = reader.front(&frame).expect("cpu opponent");
            let gpu_res = reader.front_gpu(&mut gpu).expect("gpu opponent");
            assert_eq!(gpu_res, cpu_res, "GPU == CPU on opponent");
            bench("GPU opponent (2370x1333)", 3, 20, || {
                std::hint::black_box(reader.front_gpu(&mut gpu));
            });
        }
        if let Some(frame) = load_fixture("formation") {
            gpu.ingest_rgb(&frame).unwrap();
            let cpu_res = reader.formation(&frame).expect("cpu formation");
            let gpu_res = reader.formation_gpu(&mut gpu).expect("gpu formation");
            assert_eq!(gpu_res, cpu_res, "GPU == CPU on formation");
            bench("GPU formation (2370x1333)", 3, 20, || {
                std::hint::black_box(reader.formation_gpu(&mut gpu));
            });
        }
        if let Some(frame) = load_fixture("standby") {
            gpu.ingest_rgb(&frame).unwrap();
            let cpu_res = reader.standby(&frame).expect("cpu standby");
            let mut sight = Sight::default();
            let (gpu_res, turned) = sight.read_gpu(&reader, &mut gpu).expect("gpu standby");
            assert!(!turned);
            assert_eq!(gpu_res, cpu_res, "GPU == CPU on standby");
            bench("GPU standby cold (2354x1324)", 2, 10, || {
                let mut s = Sight::default();
                std::hint::black_box(s.read_gpu(&reader, &mut gpu));
            });
            bench("GPU standby warm (Sight cached)", 5, 50, || {
                std::hint::black_box(sight.read_gpu(&reader, &mut gpu));
            });
        }
    }
}
