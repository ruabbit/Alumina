use super::*;
use std::{
    fs,
    sync::atomic::Ordering,
    time::{Duration, Instant},
};

/// The reference frames and the scripted scenes were recorded on this panel.
const RECORDED: display::ScreenSize = display::ScreenSize::RETINA_3_5;

fn bookmark_coverage(pixels:&[u8], reference:&[u8]) -> Result<f64> {
    ensure!(pixels.len()==RECORDED.frame_bytes() && reference.len()==pixels.len(), "expected Safari reference at 640 × 960");
    let points = (145..735).step_by(2).flat_map(|y| (105..515).step_by(2).map(move |x| 4*(y*640+x)));
    let mut total=0; let mut matches=0;
    for i in points.filter(|&i|reference[i..i+3].iter().all(|&c|c<80)) {
        total+=1; matches+=usize::from(pixels[i..i+3].iter().all(|&c|c<100));
    }
    ensure!(total>100,"missing Safari bookmark text reference");
    Ok(matches as f64/total as f64)
}

fn photo_stream_prompt(pixels: &[u8]) -> bool {
    // The camera puts the same dialog ten points higher than the album view.
    [(28,202),(290,202),(28,307),(290,307)].iter().all(|&(x,y)| {
        let start=4*(2*y*640+2*x); let rgb=&pixels[start..start+3];
        rgb[2]>rgb[0].saturating_add(30) && rgb[0]<110
    })
}

// Compare the strokes of both button captions on the stock iOS prompts.
// Their vertical position varies with application name and the message body.
fn alert_action(pixels: &[u8]) -> Option<(f32, f32)> {
    const LOCATION: [u64;7] = [0x2000007800024807, 0x2000004400004808, 0x2b7b4b045a6a4923, 0x290a4804d14a492c, 0x210a4944114a4828, 0x2b7a4978564ad9ef, 0x0];
    const PHOTO: [u64;7] = [0x2480700020040, 0x480800020040, 0x5a7a496306524840, 0xd14a492c024a4040, 0x114a4828020a4840, 0x5e4ad96f02566bc0, 0x0];
    let visible = |x:usize,y:usize| {
        let p=4*(2*y*640+2*x);
        (0..3).all(|c| u32::from(pixels[p+c])+u32::from(pixels[p+4+c])+
            u32::from(pixels[p+2560+c])+u32::from(pixels[p+2564+c])>820)
    };
    for y in 276..345 {
        let rows: [u64;7] = std::array::from_fn(|row| {
            let mut bits=0;
            for i in 0..64 {let x=if i<32 {60+2*i} else {195+2*(i-32)};
                bits|=u64::from(visible(x,y+row*2-6))<<i;}
            bits
        });
        for (expected, x) in [(&LOCATION,228.),(&PHOTO,90.)] {
            let mut hits=0;let mut all=0;
            for (&a,&b) in expected.iter().zip(&rows) {hits+=(a&b).count_ones();all+=(a|b).count_ones();}
            if hits*100>all*70 {return Some((x,y as f32));}
        }
    }
    None
}

fn camera_controls_visible(pixels: &[u8]) -> bool {
    let luminance=|x:usize,y:usize| pixels[(2*y*640+2*x)*4];
    // Require the actual preview pixels as well as the top controls and shutter toolbar.
    let source=crate::camera_frame::source();
    let (w,h)=source.dimensions();
    let matches=(0..4).all(|band| {
        let y=106+213*band;
        [64,168,480,576].iter().all(|&x| {
            let expected=source.preview_rgb((y-2)*w/852,h-1-x*h/640);
            let start=(640*y+x)*4;
            (0..3).all(|c| pixels[start+c].abs_diff(expected[c])<12)
        })
    });
    matches && [(12,68),(118,202),(244,310)].iter().all(|&(start,end)| {
        let mut bright=0;let mut contrasting=0;
        let background=luminance(start,48);
        for y in 17..38 {for x in start..end {let l=luminance(x,y);bright+=usize::from(l>90);contrasting+=usize::from(l.abs_diff(background)>80);}}
        bright>28 && contrasting>28
    }) && luminance(95,452)>95 && !photo_stream_prompt(pixels)
}

fn empty_albums_visible(pixels: &[u8]) -> bool {
    let pixel = |x:usize,y:usize| &pixels[(2*y*640+2*x)*4..][..3];
    let paper = [(12,90),(307,180),(12,398),(300,450)].iter().all(|&(x,y)| pixel(x,y).iter().all(|&v|v>248));
    let letters = (306..326).flat_map(|y|(70..249).map(move|x|(x,y)))
        .filter(|&(x,y)|pixel(x,y)[0]<175).count();
    paper && letters>110
}

fn tap_at(input: &input::Input, x: f32, y: f32) {
    input::enqueue(input, 1, x, y);
    std::thread::sleep(Duration::from_millis(120));
    input::enqueue(input, 3, x, y);
}

fn next_home_page(input: &input::Input) {
    input::enqueue(input, 1, 285., 200.);
    for x in (30..285).rev().step_by(10) {
        input::enqueue(input, 2, x as f32, 200.);
        std::thread::sleep(Duration::from_millis(30));
    }
    input::enqueue(input, 3, 30., 200.);
    std::thread::sleep(Duration::from_secs(3));
}

fn drag_between(input:&input::Input, (x,y):(f32,f32), (end_x,end_y):(f32,f32), steps:u32, delay:u64) {
    input::enqueue(input,1,x,y);
    std::thread::sleep(Duration::from_millis(100));
    for i in 1..=steps {
        input::enqueue(input,2,x+(end_x-x)*i as f32/steps as f32,y+(end_y-y)*i as f32/steps as f32);
        std::thread::sleep(Duration::from_millis(delay));
    }
    input::enqueue(input,3,end_x,end_y);
}

fn wait_for_launcher_view(screen:&display::Monitor, reference:&[u8], rows:std::ops::Range<usize>) -> Result<Arc<[u8]>> {
    ensure!(reference.len()==RECORDED.frame_bytes(),"invalid launcher reference");
    let started=Instant::now();let mut settled=None;
    let samples:Vec<_>=rows.step_by(6).flat_map(|y|(16..624).step_by(6).map(move |x|(y*640+x)*4)).collect();
    loop {
        if let Some(pixels)=screen.lock().unwrap().pixels.clone() {
            let hits=samples.iter().filter(|&&p| (0..3).all(|i|pixels[p+i].abs_diff(reference[p+i])<16)).count();
            if hits*100>samples.len()*93 {
                if settled.get_or_insert_with(Instant::now).elapsed()>Duration::from_millis(450) {return Ok(pixels);}
            } else {settled=None;}
        }
        ensure!(started.elapsed()<Duration::from_secs(20),"launcher did not settle at the requested icons");
        std::thread::sleep(Duration::from_millis(40));
    }
}

#[cfg(target_os="macos")]
pub(crate) fn measure_window_motion(screen: display::Monitor, input: input::Input, refs: PathBuf) -> Result<()> {
    if let Some(directory)=std::env::var_os("ARMV7_MOTION_THUMBNAILS") {
        let directory=PathBuf::from(directory);
        fs::create_dir_all(&directory)?;
        let monitor=screen.clone();
        std::thread::spawn(move || {
            let mut last_seq=0;
            let mut last=Vec::new();
            loop {
                let frame=monitor.lock().unwrap().clone();
                if frame.sequence!=last_seq && let Some(pixels)=frame.pixels {
                    last_seq=frame.sequence;
                    let mut thumb=Vec::with_capacity(120*80*3);
                    for y in (0..RECORDED.height).step_by(8) {for x in (0..640).step_by(8) {
                        let offset=(y*640+x)*4;thumb.extend_from_slice(&pixels[offset..offset+3]);
                    }}
                    if thumb!=last {
                        let mut data=b"P6\n80 120\n255\n".to_vec();
                        data.extend_from_slice(&thumb);
                        let _=fs::write(directory.join(format!("{last_seq:05}.ppm")),data);
                        last=thumb;
                    }
                }
                std::thread::sleep(Duration::from_millis(45));
            }
        });
    }
    fn mark(name:&str) { eprintln!("motion {} {name}",display::trace_time().unwrap_or_default()); }
    fn drag(input:&input::Input, start:f32, end:f32, y:f32, steps:u32, delay:u64) {
        drag_between(input,(start,y),(end,y),steps,delay);
    }
    let lock=fs::read(refs.join("qa6-lockscreen.rgba"))?;
    let home=fs::read(refs.join("qa6-first-home.rgba"))?;
    let second=fs::read(refs.join("qa-second-page.rgba"))?;
    let checkpoint=|name:&str| -> Result<()> {
        if let Some(dir)=std::env::var_os("ARMV7_MOTION_EVIDENCE") && let Some(px)=screen.lock().unwrap().pixels.clone() {
            fs::create_dir_all(&dir)?;
            fs::write(PathBuf::from(dir).join(format!("{name}.rgba")),&*px)?;
        }
        Ok(())
    };
    let wait_lock=|| -> Result<()> {
        let began=Instant::now();let mut previous=u64::MAX;
        loop {
            let f=screen.lock().unwrap().clone();
            if previous!=f.sequence && !f.asleep && let Some(px)=f.pixels {
                let mut hit=0;let mut total=0;
                for y in (84..928).step_by(17) {for x in (18..625).step_by(19) {
                    let i=4*(640*y+x);total+=1;hit+=usize::from((0..3).all(|c|px[i+c].abs_diff(lock[i+c])<20));
                }}
                if hit*100>total*88 {return Ok(());}
            }
            previous=f.sequence;ensure!(began.elapsed()<Duration::from_secs(150),"motion test could not find lock screen");
            std::thread::sleep(Duration::from_millis(12));
        }
    };
    let button=|k|{input::enqueue(&input,k,0.,0.);std::thread::sleep(Duration::from_millis(120));input::enqueue(&input,k+1,0.,0.);};
    mark("boot");wait_lock()?;mark("lock");checkpoint("lock")?;
    if std::env::var_os("ARMV7_QA_MOTION_AFTER_WAKE").is_some() {
        let start=Instant::now();while !screen.lock().unwrap().asleep {ensure!(start.elapsed()<Duration::from_secs(75),"natural sleep timed out");std::thread::sleep(Duration::from_millis(50));}
        mark("natural-off");button(4);wait_lock()?;mark("wake");
    }
    std::thread::sleep(Duration::from_millis(750));
    for (unlock,release,arrive) in [("first-unlock","first-release","first-home"),("second-unlock","second-release","second-home")] {
        if unlock=="second-unlock" {
            button(6);let start=Instant::now();while !screen.lock().unwrap().asleep {ensure!(start.elapsed()<Duration::from_secs(20),"screen did not sleep");std::thread::sleep(Duration::from_millis(30));}
            button(4);wait_lock()?;std::thread::sleep(Duration::from_millis(600));
        }
        mark(unlock);drag(&input,44.,318.,435.,20,35);mark(release);
        let settled=wait_for_launcher_view(&screen,&home,45..225);checkpoint(arrive)?;settled?;mark(arrive);
    }
    for (begin,release,end,from,to,reference) in [("page-left","left-release","second-page",285.,30.,&second),("page-right","right-release","first-page",30.,285.,&home)] {
        mark(begin);drag(&input,from,to,200.,20,20);mark(release);
        let settled=wait_for_launcher_view(&screen,reference,45..225);checkpoint(end)?;settled?;mark(end);
    }
    std::thread::sleep(Duration::from_millis(100));Ok(())
}

#[cfg(target_os="macos")]
fn interact(screen: &display::Monitor, input: &input::Input, task: &std::thread::JoinHandle<Result<u32>>, evidence: &std::path::Path, timeout: Duration) -> Result<()> {
    // An external acceptance driver chooses normal touch events from frames.
    let mut step=0;let began=Instant::now();
    loop {
        ensure!(began.elapsed()<timeout && !task.is_finished(),"guest input session timed out");
        let command=evidence.join(format!("step-{step}.txt"));
        if let Ok(text)=fs::read_to_string(command){
            let fields=text.split_whitespace().collect::<Vec<_>>();
            match fields.as_slice(){
                ["contact",phase,x,y] => {
                    let phase:u32=phase.parse()?;
                    ensure!((1..=3).contains(&phase),"invalid single-contact phase");
                    input::enqueue(input,phase,x.parse()?,y.parse()?);
                }
                ["contacts",phase,x1,y1,x2,y2] => {
                    let phase:u32=phase.parse()?;
                    ensure!((8..=10).contains(&phase),"invalid two-contact phase");
                    let mut packet=[0;20]; packet[0]=phase as u8;
                    for (word,n) in packet[4..].chunks_exact_mut(4).zip([x1,y1,x2,y2]) {word.copy_from_slice(&n.parse::<f32>()?.to_le_bytes());}
                    input::push(input,packet);
                }
                ["keyboard",phase,flags,usage,text,base] => {
                    let phase:u32=phase.parse()?;
                    ensure!((11..=12).contains(&phase),"invalid key phase");
                    let mut packet=[0;20]; packet[0]=phase as u8;
                    for (word,n) in packet[4..].chunks_exact_mut(4).zip([flags,usage,text,base]) {word.copy_from_slice(&n.parse::<u32>()?.to_le_bytes());}
                    input::push(input,packet);
                }
                ["tap",x,y]=>tap_at(&input,x.parse()?,y.parse()?),
                ["drag",x,y,ex,ey] => drag_between(&input,(x.parse()?,y.parse()?),(ex.parse()?,ey.parse()?),24,30),
                ["page-left"] => next_home_page(&input),
                ["power"] => { input::enqueue(&input,6,0.,0.); std::thread::sleep(Duration::from_millis(120)); input::enqueue(&input,7,0.,0.); }
                ["home"]=>{input::enqueue(&input,4,0.,0.);std::thread::sleep(Duration::from_millis(120));input::enqueue(&input,5,0.,0.);},
                ["frame"]=>{
                    let pixels = screen.lock().unwrap().pixels.clone();
                    let Some(frame) = pixels else {
                        std::thread::sleep(Duration::from_millis(40));
                        continue;
                    };
                    fs::write(evidence.join(format!("view-{step}.rgba")), &*frame)?;
                    // The panel can be powered down while its last image stays
                    // readable, so publish the power state next to the pixels.
                    fs::write(evidence.join(format!("view-{step}.state")), if screen.lock().unwrap().asleep { "asleep\n" } else { "awake\n" })?;
                },
                ["done"]=>break,
                _=>anyhow::bail!("invalid guest test input"),
            }
            fs::write(evidence.join(format!("ack-{step}")),[])?;step+=1;
        }else{std::thread::sleep(Duration::from_millis(40));}
    }
    Ok(())
}

pub fn check(paths: Paths, refs: PathBuf, evidence: PathBuf) -> Result<()> {
    fs::create_dir_all(&evidence)?;
    let setup_session = std::env::var("ARMV7_QA_SCENE").as_deref() == Ok("setup");
    // An interactive session is driven from outside and compares nothing, so it runs on any panel.
    let (lock, home) = if cfg!(target_os="macos") && setup_session { Default::default() } else {
        #[cfg(target_os="macos")]
        ensure!(paths.release.device.screen_size() == RECORDED,
            "the recorded scenes cover {} × {} only; use ARMV7_QA_SCENE=setup for {}", RECORDED.width, RECORDED.height, paths.release.device.display_name());
        let (lock, home) = (fs::read(refs.join("qa6-lockscreen.rgba"))?, fs::read(refs.join("qa6-first-home.rgba"))?);
        ensure!(lock.len() == RECORDED.frame_bytes() && home.len() == lock.len(), "expected two {} × {} RGBA reference frames", RECORDED.width, RECORDED.height);
        (lock, home)
    };
    let samples: Vec<_> = (100..925)
        .step_by(23)
        .flat_map(|y| (17..630).step_by(21).map(move |x| 4 * (640 * y + x)))
        .collect();
    let score = |frame: &[u8], reference: &[u8]| {
        samples
            .iter()
            .filter(|&&i| {
                (i..i + 3)
                    .map(|j| frame[j].abs_diff(reference[j]) as u32)
                    .sum::<u32>()
                    < 36
            })
            .count() as f64
            / samples.len() as f64
    };
    let screen = display::Monitor::default();
    let input = input::Input::default();
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let (monitor, control, keys) = (screen.clone(), stop.clone(), input.clone());
    let task = std::thread::spawn(move || {
        run(
            &paths,
            "/sbin/launchd",
            true,
            if setup_session { u64::MAX } else { 12_000_000_000 },
            &control,
            keys,
            monitor,
            |s| println!("{}", s.trim_end()),
        )
    });
    let mut sequence = 0;
    let mut stage = 0;
    let mut release = None;
    let mut deadline = start + Duration::from_secs(360);
    let result = (|| -> Result<()> {
        #[cfg(target_os="macos")]
        if setup_session {
            return interact(&screen,&input,&task,&evidence,Duration::from_secs(1800));
        }
        loop {
            ensure!(!task.is_finished(), "guest stopped before stage {stage}");
            ensure!(
                Instant::now() < deadline,
                "stage {stage} timed out at frame {sequence}"
            );
            std::thread::sleep(Duration::from_millis(15));
            let frame = screen.lock().unwrap().clone();
            if frame.sequence == sequence {
                continue;
            }
            sequence = frame.sequence;
            let Some(pixels) = frame.pixels else {
                continue;
            };
            if std::env::var_os("ARMV7_TRACE_LATEST_FRAME").is_some() {
                let tmp = evidence.join("latest.tmp");
                fs::write(&tmp, &*pixels)?;
                fs::rename(tmp, evidence.join("latest.rgba"))?;
            }
            if std::env::var_os("ARMV7_TRACE_FRAMES").is_some() && sequence < 120 {
                fs::write(evidence.join(format!("observed-{sequence}.rgba")), &*pixels)?;
            }
            if let Some(released) = release {
                if stage == 3 { println!("unlock frame {sequence} {:.3}", Instant::now().duration_since(released).as_secs_f64()); }
            }
            let (l, h) = (score(&pixels, &lock), score(&pixels, &home));
            println!(
                "frame={sequence} time={:.3} asleep={} lock={l:.3} home={h:.3}",
                start.elapsed().as_secs_f64(),
                frame.asleep
            );
            let name = match stage {
                0 if !frame.asleep && l > 0.88 => "lock",
                1 if frame.asleep => "off",
                2 if !frame.asleep && l > 0.88 => "wake",
                3 if !frame.asleep && h > 0.85 => "home",
                _ => continue,
            };
            fs::write(evidence.join(format!("{name}.rgba")), &*pixels)?;
            println!("accepted {name} {:.3}s", start.elapsed().as_secs_f64());
            stage += 1;
            deadline = Instant::now() + Duration::from_secs(180);
            match stage {
                2 => {
                    input::enqueue(&input, 4, 0., 0.);
                    std::thread::sleep(Duration::from_millis(120));
                    input::enqueue(&input, 5, 0., 0.);
                }
                3 => {
                    std::thread::sleep(Duration::from_millis(800));
                    input::enqueue(&input, 1, 44., 435.);
                    std::thread::sleep(Duration::from_millis(800));
                    for x in (54..=318).step_by(10) {
                        input::enqueue(&input, 2, x as f32, 435.);
                        std::thread::sleep(Duration::from_millis(220));
                    }
                    release = Some(Instant::now());
                    input::enqueue(&input, 3, 318., 435.);
                }
                4 => {
                    match std::env::var("ARMV7_QA_SCENE").as_deref() {
                        #[cfg(target_os="macos")]
                        Ok("network" | "interaction") => {
                            interact(&screen,&input,&task,&evidence,Duration::from_secs(240))?;
                        }
                        Ok("folder") => {
                            std::thread::sleep(Duration::from_millis(600));
                            next_home_page(&input);
                            fs::write(evidence.join("folder.rgba"), &**screen.lock().unwrap().pixels.as_ref().unwrap())?;
                            let coord=std::env::var("ARMV7_QA_FOLDER_X").ok().and_then(|v|v.parse().ok()).unwrap_or(121.);
                            input::enqueue(&input, 1, coord, 60.); std::thread::sleep(Duration::from_millis(110));input::enqueue(&input, 3, coord, 60.);
                            std::thread::sleep(Duration::from_secs(3));fs::write(evidence.join("inside.rgba"), &**screen.lock().unwrap().pixels.as_ref().unwrap())?;
                        }
                        Ok("apps") => {
                            let spec=std::env::var("ARMV7_QA_APP").unwrap(); let mut fields=spec.split(','); let name=fields.next().unwrap();let x=fields.next().unwrap().parse()?;let y=fields.next().unwrap().parse()?;
                            let page = fields.next().unwrap_or("first");
                            std::thread::sleep(Duration::from_millis(800));
                            let mut destinations = vec![Arc::<[u8]>::from(home.as_slice())];
                            if page == "second" || page == "utilities" {
                                next_home_page(&input);
                                let second=wait_for_launcher_view(&screen,&fs::read(refs.join("qa-second-page.rgba"))?,45..225)?;
                                ensure!(score(&second,&home)<0.85, "page swipe failed");
                                destinations.push(second);
                            }
                            if page == "utilities" {
                                tap_at(&input, 121., 60.);
                                std::thread::sleep(Duration::from_secs(5));
                                let folder=wait_for_launcher_view(&screen,&fs::read(refs.join("qa-utilities.rgba"))?,240..420)?;
                                ensure!(score(&folder,destinations.last().unwrap())<0.85, "folder did not open");
                                destinations.push(folder);
                            }
                            let tap=Instant::now();
                            tap_at(&input,x,y);
                            let mut saved=0;let mut last=0;let mut departed=false;println!("APP tap {name}");
                            for sec in [1,3,8,18] { std::thread::sleep(Duration::from_secs(sec)-tap.elapsed().min(Duration::from_secs(sec)));let f=screen.lock().unwrap().clone(); if let Some(px)=f.pixels{fs::write(evidence.join(format!("app-{sec}.rgba")), &*px)?;println!("APP sample {name} {sec} {} {} home={:.3}",f.sequence,f.asleep,score(&px,&home));departed |= score(&px, destinations.last().unwrap()) < 0.85; saved+=1;last=f.sequence;} }
                            if std::env::var_os("ARMV7_QA_REOPEN").is_some() {
                                let first = fs::read(evidence.join("app-18.rgba"))?;
                                if name == "Safari" {
                                    let coverage=bookmark_coverage(&first,&fs::read(refs.join("qa-bookmarks.rgba"))?)?;
                                    println!("APP first bookmarks match={coverage:.3}");
                                    ensure!(coverage>0.85,"Safari did not show the bookmark list on first launch");
                                }
                                if name=="Photos" || name=="Camera" {
                                    let mut dismissed = false;
                                    let mut last_button = None;
                                    let deadline=Instant::now()+Duration::from_secs(30);
                                    loop {
                                        let frame=screen.lock().unwrap().clone();
                                        if let Some(pixels)=frame.pixels {
                                            if let Some((x,y)) = alert_action(&pixels) {
                                                if last_button.is_none_or(|when:Instant| when.elapsed()>Duration::from_secs(2)) {
                                                    tap_at(&input,x,y);
                                                    last_button=Some(Instant::now());
                                                    println!("APP tapped {name} alert button at {x},{y}");
                                                    dismissed=true;
                                                }
                                            }
                                            let ready=if name=="Camera" {camera_controls_visible(&pixels)} else {empty_albums_visible(&pixels)};
                                            if ready && score(&pixels,&home)<0.55 {
                                                let file=if name=="Camera" {"app-camera.rgba"} else {"app-albums.rgba"};
                                                fs::write(evidence.join(file),&*pixels)?;
                                                if dismissed { println!("APP dismissed first-launch prompts"); }
                                                break;
                                            }
                                            if Instant::now()>=deadline { fs::write(evidence.join("app-incomplete.rgba"),&*pixels)?; }
                                        }
                                        ensure!(Instant::now()<deadline,"{name} content did not become ready");
                                        std::thread::sleep(Duration::from_millis(50));
                                    }
                                }
                            }
                            if name == "Compass" {
                                let current = screen.lock().unwrap().pixels.clone();
                                if let Some((x,y)) = current.as_deref().and_then(alert_action) {
                                    tap_at(&input,x,y);
                                    println!("APP tapped Cancel on Compass location prompt");
                                    let began = Instant::now();
                                    while screen.lock().unwrap().pixels.as_deref().and_then(alert_action).is_some() {
                                        ensure!(began.elapsed()<Duration::from_secs(10),"Compass location prompt remained visible");
                                        std::thread::sleep(Duration::from_millis(60));
                                    }
                                }
                            }
                            input::enqueue(&input,4,0.,0.); std::thread::sleep(Duration::from_millis(130));input::enqueue(&input,5,0.,0.);
                            let mut returned = false;
                            let mut last_modal_tap:Option<Instant>=None;
                            let began=Instant::now();
                            while began.elapsed()<Duration::from_secs(12) {
                                std::thread::sleep(Duration::from_millis(30));
                                let f=screen.lock().unwrap().clone();
                                if let Some(px)=f.pixels.as_deref() && !f.asleep {
                                    if f.sequence!=last && destinations.iter().any(|expected|score(px,expected)>0.85) {
                                        println!("APP home {name} {saved}");returned=true;break;
                                    }
                                    if matches!(name,"Camera"|"Compass"|"Photos") {
                                        if let Some((x,y))=alert_action(px) {
                                            if last_modal_tap.is_none_or(|t| t.elapsed()>Duration::from_secs(2)) {
                                                tap_at(&input,x,y);last_modal_tap=Some(Instant::now());
                                                println!("APP answered {name} system alert while returning home");
                                            }
                                        } else if last_modal_tap.is_some_and(|t| t.elapsed()>Duration::from_millis(600)) {
                                            input::enqueue(&input,4,0.,0.);std::thread::sleep(Duration::from_millis(130));input::enqueue(&input,5,0.,0.);
                                            last_modal_tap=None;
                                        }
                                    }
                                }
                                if task.is_finished(){break;}
                            }
                            if !returned && let Some(px)=screen.lock().unwrap().pixels.clone(){fs::write(evidence.join("return-failed.rgba"),&*px)?;}
                            ensure!(departed, "{name} did not leave its launcher");
                            ensure!(returned, "{name} did not return to the home screen");
                            if std::env::var_os("ARMV7_QA_REOPEN").is_some() {
                                std::thread::sleep(Duration::from_secs(1));
                                input::enqueue(&input,1,x,y);
                                std::thread::sleep(Duration::from_millis(120));
                                input::enqueue(&input,3,x,y);
                                let reopened = Instant::now();
                                let reference=if name == "Safari" {
                                    fs::read(refs.join("qa-bookmarks.rgba"))?
                                } else if name=="Photos" {
                                    fs::read(evidence.join("app-albums.rgba"))?
                                } else if name=="Camera" {
                                    fs::read(evidence.join("app-camera.rgba"))?
                                } else { fs::read(evidence.join("app-18.rgba"))? };
                                let mut bookmarks_pressed = false;
                                let mut last_alert = None;
                                std::thread::sleep(Duration::from_secs(1));
                                loop {
                                ensure!(!task.is_finished(),"{name} stopped while reopening");
                                let frame=screen.lock().unwrap().clone();
                                let pixels=frame.pixels.context("missing reopened application frame")?;
                                let similarity=if name == "Safari" {
                                    bookmark_coverage(&pixels, &reference)?
                                } else { score(&pixels,&reference) };
                                if matches!(name,"Photos"|"Camera") && let Some((x,y))=alert_action(&pixels)
                                    && last_alert.is_none_or(|when:Instant|when.elapsed()>Duration::from_secs(2)) {
                                    tap_at(&input,x,y);last_alert=Some(Instant::now());
                                    println!("APP tapped {name} alert button on reopen at {x},{y}");
                                }
                                let content_ready=match name { "Photos"=>empty_albums_visible(&pixels), "Camera"=>camera_controls_visible(&pixels), _=>true };
                                if !frame.asleep && content_ready && score(&pixels,&home)<0.55 && similarity>0.85 {
                                    fs::write(evidence.join("reopened.rgba"), &*pixels)?;
                                    println!("APP reopened {name} match={similarity:.3} elapsed={:.3}",reopened.elapsed().as_secs_f64());
                                    if name=="Camera" && std::env::var_os("ARMV7_QA_CAMERA_CYCLES").is_some() {
                                        for (i,delay) in [120,250,600,1200,450,100,320,800].into_iter().enumerate() {
                                            std::thread::sleep(Duration::from_millis(delay));
                                            input::enqueue(&input,4,0.,0.);std::thread::sleep(Duration::from_millis(130));input::enqueue(&input,5,0.,0.);
                                            for want_home in [true,false] {
                                                if !want_home {std::thread::sleep(Duration::from_millis(800));tap_at(&input,x,y);}
                                                let wait=Instant::now();let mut answered:Option<Instant>=None;loop {
                                                    ensure!(!task.is_finished(),"guest stopped in camera cycle {}",i+1);
                                                    let snapshot=screen.lock().unwrap().pixels.clone();
                                                    if let Some(px)=snapshot {
                                                        if if want_home {score(&px,&home)>0.85} else {camera_controls_visible(&px) && score(&px,&reference)>0.85} {break;}
                                                        if let Some((x,y))=alert_action(&px) {
                                                            if answered.is_none_or(|t| t.elapsed()>Duration::from_secs(2)) {
                                                                tap_at(&input,x,y);answered=Some(Instant::now());
                                                                println!("APP answered Camera prompt in cycle {}",i+1);
                                                            }
                                                        } else if want_home && answered.is_some_and(|t| t.elapsed()>Duration::from_millis(600)) {
                                                            input::enqueue(&input,4,0.,0.);std::thread::sleep(Duration::from_millis(130));input::enqueue(&input,5,0.,0.);answered=None;
                                                        }
                                                        if wait.elapsed()>=Duration::from_secs(20) {fs::write(evidence.join(format!("cycle-{}-timeout.rgba",i+1)),&*px)?;}
                                                    }
                                                    ensure!(wait.elapsed()<Duration::from_secs(20),"camera cycle {} timed out waiting for {}",i+1,if want_home {"home"} else {"preview"});
                                                    std::thread::sleep(Duration::from_millis(50));
                                                }
                                            }
                                            println!("APP camera cycle {} passed",i+1);
                                        }
                                    }
                                    break;
                                }
                                if name == "Safari" && !bookmarks_pressed && reopened.elapsed()>Duration::from_secs(5) {
                                    fs::write(evidence.join("before-bookmarks.rgba"), &*pixels)?;
                                    tap_at(&input,221.,458.);
                                    bookmarks_pressed = true;
                                    println!("APP tapped Safari bookmarks");
                                }
                                if reopened.elapsed()>Duration::from_secs(20) {
                                    fs::write(evidence.join("reopen-failed.rgba"), &*pixels)?;
                                    anyhow::bail!("{name} reopen frame differs ({similarity:.3})");
                                }
                                std::thread::sleep(Duration::from_millis(100));
                                }
                            }
                        }
                        Ok("settings") => {
                            let reference=fs::read(refs.join("qa6-first-settings.rgba"))?;
                            std::thread::sleep(Duration::from_millis(600));
                            let tap=Instant::now(); input::enqueue(&input,1,273.,328.);std::thread::sleep(Duration::from_millis(110));input::enqueue(&input,3,273.,328.);
                            println!("settings tap");
                            while tap.elapsed()<Duration::from_secs(120) {
                                std::thread::sleep(Duration::from_millis(15));let f=screen.lock().unwrap().clone();if sequence==f.sequence{continue;}sequence=f.sequence;
                                let px=f.pixels.unwrap();let similarity=score(&px,&reference);
                                println!("settings sample {:.3} {similarity:.3}",tap.elapsed().as_secs_f64());
                                if similarity>0.85{fs::write(evidence.join("settings.rgba"), &*px)?;return Ok(());}
                            }
                            anyhow::bail!("settings screen timed out");
                        }
                        _ => {}
                    }
                    return Ok(());
                },
                _ => {}
            }
        }
    })();
    stop.store(true, Ordering::Relaxed);
    let guest = task.join().expect("runtime panicked");
    match guest {
        Err(error) if error.to_string() == "stopped" => {},
        Err(error) => return Err(error.context("display check guest stopped")),
        Ok(code) => anyhow::bail!("display check guest exited with status {code}"),
    }
    result
}

#[cfg(test)]
#[test]
#[ignore = "boots an iOS 5 system pack and checks the SpringBoard display"]
fn springboard_display() -> Result<()> {
    check(
        paths(None)?,
        std::env::var_os("ARMV7_REFERENCE_DIR")
            .context("reference directory")?
            .into(),
        std::env::var_os("ARMV7_EVIDENCE_DIR")
            .context("evidence directory")?
            .into(),
    )
}
