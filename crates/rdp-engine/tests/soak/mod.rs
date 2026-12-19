//! Opt-in workloads for scripts/rdp-soak.py. Each process runs one load level.

use std::hint::black_box;
use std::time::Instant;

use super::*;

fn settings() -> (usize, Duration) {
    let count = std::env::var("PEARL_SOAK_SESSIONS").expect("session count");
    let seconds = std::env::var("PEARL_SOAK_SECONDS").expect("duration");
    let count = count.parse().expect("numeric session count");
    let seconds = seconds.parse().expect("numeric duration");
    assert!(matches!(count, 4 | 8 | 16 | 32));
    assert!((10..=86400).contains(&seconds));
    (count, Duration::from_secs(seconds))
}

/// One full copy on activation, like the visible view before GPU upload.
/// Capture lock contention too. The fixed cadence bounds sample storage.
fn sample(frame: &Mutex<FrameBuffer>, signal: &RenderSignal, samples: &mut Vec<Duration>) {
    let start = Instant::now();
    signal.clear();
    let frame = frame.lock().expect("frame");
    assert!(!frame.is_empty());
    let pixels = frame.data().to_vec();
    drop(frame);
    samples.push(start.elapsed());
    black_box(pixels);
}

fn report(mut samples: Vec<Duration>, size: (u32, u32)) {
    samples.sort_unstable();
    let p95 = samples[(samples.len() * 95).div_ceil(100) - 1];
    eprintln!(
        "resolution={}x{} focus_samples={} p95_copy_us={}",
        size.0,
        size.1,
        samples.len(),
        p95.as_micros()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "run scripts/rdp-shadow-test.sh --soak"]
async fn shadow() {
    let (count, duration) = settings();
    let env = env().expect("local test server required");
    let mut sessions = Vec::new();
    let mut guards = Vec::new();
    for _ in 0..count {
        let verifier = Arc::new(Verifier {
            accept: true,
            seen: Mutex::new(Vec::new()),
        });
        let mut run = start(&env, &env.password, verifier);
        guards.push(run.cancel.clone().drop_guard());
        let status = run
            .until_status(|s| *s == SessionStatus::Connected || s.can_reconnect())
            .await;
        assert_eq!(status.name(), "connected");
        tokio::time::timeout(WAIT, async {
            loop {
                run.signal.clear();
                if run.frame.lock().expect("frame").generation() > 2 {
                    break;
                }
                assert!(run.events.recv().await.is_some(), "no first frame");
            }
        })
        .await
        .expect("first frame timeout");
        sessions.push(run);
    }

    let generation = |run: &Running| run.frame.lock().expect("frame").generation();
    let mut previous: Vec<_> = sessions.iter().map(generation).collect();
    let mut samples = Vec::new();
    let start = Instant::now();
    let mut last_check = start;
    while start.elapsed() < duration {
        for run in &mut sessions {
            assert!(!run.task.is_finished(), "session ended early");
            while let Ok(event) = run.events.try_recv() {
                if let EngineEvent::Status(status) = event {
                    assert_eq!(status.name(), "connected");
                }
            }
        }
        let active = &sessions[samples.len() % count];
        sample(&active.frame, &active.signal, &mut samples);
        tokio::time::sleep(Duration::from_millis(250)).await;
        // The disposable Xvfb screen changes twice per second. A stale
        // image is a failure even if its engine still reports Connected.
        if last_check.elapsed() >= Duration::from_secs(10) {
            for (run, before) in sessions.iter().zip(&mut previous) {
                let current = generation(run);
                assert!(current > *before, "no frame changes in 10 seconds");
                *before = current;
            }
            last_check = Instant::now();
        }
    }
    let size = {
        let frame = sessions[0].frame.lock().expect("frame");
        (frame.width(), frame.height())
    };
    drop(guards);
    tokio::time::timeout(WAIT, async {
        for run in sessions {
            run.task.await.expect("engine panic");
        }
    })
    .await
    .expect("engines did not stop");
    eprintln!("FreeRDP={}", rdp_engine::backend_version().expect("native"));
    report(samples, size);
}

#[test]
#[ignore = "run scripts/rdp-soak.py frames"]
fn frames() {
    const WIDTH: u32 = 1920;
    const HEIGHT: u32 = 1080;
    let (count, duration) = settings();
    let surfaces: Vec<_> = (0..count)
        .map(|_| {
            let mut frame = FrameBuffer::default();
            frame.resize(WIDTH, HEIGHT).expect("frame geometry");
            (Mutex::new(frame), RenderSignal::default())
        })
        .collect();
    let mut samples = Vec::new();
    let stop = Instant::now() + duration;
    std::thread::scope(|scope| {
        for (frame, signal) in &surfaces {
            scope.spawn(move || {
                let stride = WIDTH as usize * 4;
                let mut pixels = vec![0xffu8; stride * HEIGHT as usize];
                let mut ticks = 0u32;
                while Instant::now() < stop {
                    // A small dirty rectangle, with a full refresh every second.
                    pixels[0] = pixels[0].wrapping_add(1);
                    let (w, h) = if ticks.is_multiple_of(20) {
                        (WIDTH, HEIGHT)
                    } else {
                        (320, 180)
                    };
                    frame
                        .lock()
                        .expect("frame")
                        .copy_rect(&pixels, stride, 0, 0, w, h)
                        .expect("copy");
                    signal.mark();
                    ticks += 1;
                    std::thread::sleep(Duration::from_millis(50));
                }
                assert!(ticks > 1, "stalled frame producer");
            });
        }
        while Instant::now() < stop {
            let (frame, signal) = &surfaces[samples.len() % count];
            sample(frame, signal, &mut samples);
            std::thread::sleep(Duration::from_millis(250));
        }
    });
    report(samples, (WIDTH, HEIGHT));
}
