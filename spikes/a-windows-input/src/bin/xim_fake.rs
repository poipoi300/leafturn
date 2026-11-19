//! An XIM server driven by `spike_a::engine`, for testing GPUI's X11 IME path.
//!
//! Run it on the X display under test before the probe, with the probe started
//! under `XMODIFIERS=@im=spike_a_xim`. Protocol glue only: the key handling
//! lives in the tested `engine` module.

#[cfg(target_os = "linux")]
mod server {
    use spike_a::engine::{Action, Engine};
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::KeyPressEvent;
    use xim::x11rb::X11rbServer;
    use xim::{InputStyle, Server, ServerError, ServerHandler, UserInputContext, XimConnections};

    struct Handler {
        engine: Engine,
    }

    impl<S: Server<XEvent = KeyPressEvent>> ServerHandler<S> for Handler {
        type InputContextData = ();
        type InputStyleArray = [InputStyle; 1];

        fn new_ic_data(&mut self, _: &mut S, _: InputStyle) -> Result<(), ServerError> {
            Ok(())
        }

        fn input_styles(&self) -> Self::InputStyleArray {
            [InputStyle::PREEDIT_CALLBACKS | InputStyle::STATUS_NOTHING]
        }

        fn filter_events(&self) -> u32 {
            1
        }

        fn handle_connect(&mut self, _: &mut S) -> Result<(), ServerError> {
            eprintln!("xim-fake: client connected");
            Ok(())
        }

        fn handle_create_ic(
            &mut self,
            server: &mut S,
            user_ic: &mut UserInputContext<()>,
        ) -> Result<(), ServerError> {
            server.set_event_mask(&user_ic.ic, 1, 0)
        }

        fn handle_forward_event(
            &mut self,
            server: &mut S,
            user_ic: &mut UserInputContext<()>,
            event: &KeyPressEvent,
        ) -> Result<bool, ServerError> {
            let (actions, consumed) = self.engine.key(event.detail);
            for action in actions {
                match action {
                    Action::Preedit(text) => server.preedit_draw(&mut user_ic.ic, &text)?,
                    Action::Commit(text) => server.commit(&user_ic.ic, &text)?,
                }
            }
            Ok(consumed)
        }

        fn handle_destroy_ic(
            &mut self,
            _: &mut S,
            _: UserInputContext<()>,
        ) -> Result<(), ServerError> {
            Ok(())
        }

        fn handle_reset_ic(
            &mut self,
            _: &mut S,
            _: &mut UserInputContext<()>,
        ) -> Result<String, ServerError> {
            self.engine = Engine::new();
            Ok(String::new())
        }

        fn handle_set_ic_values(
            &mut self,
            _: &mut S,
            _: &mut UserInputContext<()>,
        ) -> Result<(), ServerError> {
            Ok(())
        }

        fn handle_set_focus(
            &mut self,
            _: &mut S,
            _: &mut UserInputContext<()>,
        ) -> Result<(), ServerError> {
            Ok(())
        }

        fn handle_unset_focus(
            &mut self,
            _: &mut S,
            _: &mut UserInputContext<()>,
        ) -> Result<(), ServerError> {
            Ok(())
        }
    }

    pub fn run() -> Result<(), Box<dyn std::error::Error>> {
        let (connection, screen) = x11rb::rust_connection::RustConnection::connect(None)?;
        let mut server = X11rbServer::init(&connection, screen, "spike_a_xim", xim::ALL_LOCALES)?;
        let mut connections = XimConnections::new();
        let mut handler = Handler {
            engine: Engine::new(),
        };
        loop {
            let event = connection.wait_for_event()?;
            // A client that disconnects uncleanly must not take the server down:
            // report the error and keep serving the next one.
            if let Err(error) = server.filter_event(&event, &mut connections, &mut handler) {
                eprintln!("xim-fake: {error}");
            }
        }
    }
}

fn main() {
    #[cfg(target_os = "linux")]
    if let Err(error) = server::run() {
        eprintln!("xim-fake: {error}");
        std::process::exit(1);
    }
    #[cfg(not(target_os = "linux"))]
    eprintln!("xim-fake only runs on Linux/X11");
}
