//! A scripted host for the orchestration tests: every call is recorded and
//! answered by a handler the test supplies.

use std::cell::RefCell;

use crate::forge_text::host::{Host, Output};

/// Answers one call from its program, arguments, and standard input.
pub(super) type Handler = Box<dyn Fn(&str, &[String], &str) -> Output>;

/// One recorded call.
pub(super) struct Call {
    pub(super) arguments: Vec<String>,
    pub(super) input: String,
    pub(super) program: String,
}

impl Call {
    /// The call as one line, to match fragments against.
    pub(super) fn line(&self) -> String {
        format!("{} {}", self.program, self.arguments.join(" "))
    }
}

/// A host that records calls and sleeps instead of waiting.
pub(super) struct ScriptedHost {
    calls: RefCell<Vec<Call>>,
    handler: Handler,
    sleeps: RefCell<Vec<u64>>,
}

impl ScriptedHost {
    pub(super) fn new(handler: Handler) -> Self {
        Self {
            calls: RefCell::default(),
            handler,
            sleeps: RefCell::default(),
        }
    }

    /// The lines of the calls that contain `fragment`.
    pub(super) fn lines(&self, fragment: &str) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .map(Call::line)
            .filter(|line| line.contains(fragment))
            .collect()
    }

    /// The arguments of the calls whose line contains `fragment`.
    pub(super) fn arguments(&self, fragment: &str) -> Vec<Vec<String>> {
        self.calls
            .borrow()
            .iter()
            .filter(|call| call.line().contains(fragment))
            .map(|call| call.arguments.clone())
            .collect()
    }

    /// The standard input of the calls whose line contains `fragment`.
    pub(super) fn inputs(&self, fragment: &str) -> Vec<String> {
        self.calls
            .borrow()
            .iter()
            .filter(|call| call.line().contains(fragment))
            .map(|call| call.input.clone())
            .collect()
    }

    pub(super) fn sleeps(&self) -> Vec<u64> {
        self.sleeps.borrow().clone()
    }
}

impl Host for ScriptedHost {
    fn run(&self, program: &str, arguments: &[String], input: &str) -> Result<Output, String> {
        self.calls.borrow_mut().push(Call {
            arguments: arguments.to_vec(),
            input: input.to_string(),
            program: program.to_string(),
        });

        Ok((self.handler)(program, arguments, input))
    }

    fn sleep(&self, seconds: u64) {
        self.sleeps.borrow_mut().push(seconds);
    }
}

/// A successful answer.
pub(super) fn ok(stdout: &str) -> Output {
    Output {
        stderr: String::new(),
        stdout: stdout.to_string(),
        success: true,
    }
}

/// A failed answer.
pub(super) fn failed(stderr: &str) -> Output {
    Output {
        stderr: stderr.to_string(),
        stdout: String::new(),
        success: false,
    }
}
