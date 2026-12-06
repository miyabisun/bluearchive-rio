//! Release benchmark for bluearchive-rio recognition, GPU diff/face compute, and overlay drawing.
//!
//! Run from the repository root:
//!   cargo run --release --example bench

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

fn main() {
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
    bench("overlay::Surface (8 marks, dirty)", 3, 100, || {
        std::hint::black_box(surface.render(&marks));
    });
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
    bench("overlay::Surface (swap, dirty)", 3, 100, || {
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
