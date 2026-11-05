use crate::{app::Application, ui};
use crossterm::{
    cursor::{Hide, Show},
    event::{DisableMouseCapture, EnableMouseCapture, Event, EventStream, KeyEventKind},
    execute,
    terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen},
};
use futures_util::StreamExt;
use ratatui::{backend::CrosstermBackend, Terminal};
use std::{io, time::Duration};
use tokio::time::{self, Instant, MissedTickBehavior};

fn restore() {
    let _ = execute!(
        io::stdout(),
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show
    );
    let _ = disable_raw_mode();
}
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        restore();
    }
}

pub async fn run(mut app: Application) -> io::Result<()> {
    enable_raw_mode()?;
    let _guard = Guard;
    execute!(io::stdout(), EnterAlternateScreen, EnableMouseCapture, Hide)?;
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        restore();
        hook(info);
    }));
    let mut terminal = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    terminal.clear()?;
    let mut input = EventStream::new();
    let mut redraw = time::interval(Duration::from_millis(100));
    redraw.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut hits = Vec::new();
    while !app.quit {
        tokio::select! {
            event=input.next()=>match event {
                Some(Ok(Event::Key(key))) if key.kind==KeyEventKind::Press=>app.key(key),
                Some(Ok(Event::Mouse(mouse)))=>app.mouse(mouse,&hits),
                Some(Ok(Event::Resize(width,height)))=>app.resize(width,height),
                Some(Err(error))=>return Err(error),
                None=>break,
                _=>{}
            },
            _=app.next_update()=>{},
            _=tokio::signal::ctrl_c()=>app.quit=true,
            _=redraw.tick()=>{
                let size=terminal.size()?;
                app.resize(size.width,size.height);
                app.tick(Instant::now());
                terminal.draw(|frame|hits=ui::draw(frame,&app))?;
            }
        }
    }
    Ok(())
}
