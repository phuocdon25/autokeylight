//! Whether this user's local desktop session is the one in front of the user.

use crate::fault::Fault;

/// The properties of a logind session that matter here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Session {
    pub active: bool,
    pub remote: bool,
    pub seat: String,
    pub class: String,
    pub locked: bool,
    /// The screen is blank, with or without a lock.
    pub blank: bool,
}

impl Session {
    /// `Err` explains why the keyboard must be left alone.
    pub fn may_control(&self) -> Result<(), &'static str> {
        // The login screen runs a graphical session (class "greeter") too.
        if !self.class.starts_with("user") {
            Err("not a regular user session")
        } else if self.remote || self.seat.is_empty() {
            Err("not a local desktop session")
        } else if !self.active {
            Err("another session is in the foreground")
        } else {
            Ok(())
        }
    }
}

pub trait SessionPort {
    fn session(&mut self) -> Result<Session, Fault>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_active_local_user_session_controls() {
        let good = Session {
            active: true,
            remote: false,
            seat: "seat0".into(),
            class: "user".into(),
            locked: false,
            blank: false,
        };
        assert!(good.may_control().is_ok());
        for bad in [
            Session {
                active: false,
                ..good.clone()
            },
            Session {
                remote: true,
                ..good.clone()
            },
            Session {
                seat: String::new(),
                ..good.clone()
            },
            Session {
                class: "greeter".into(),
                ..good.clone()
            },
        ] {
            assert!(bad.may_control().is_err(), "{bad:?}");
        }
    }
}
