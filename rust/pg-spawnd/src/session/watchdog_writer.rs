//! Read-only identity lookup for a watchdog or status reader observing a live writer.
use super::{paths::resolve, policy, request::valid_id, role_of, Paths};
use serde_json::json;
use std::{
    io::{self, Write},
    path::Path,
};

/// Print the observed writer's matching spec and exclude the writer from duplicate stops.
pub(super) fn run(args: &[String], paths: &Paths, out: &mut dyn Write) -> io::Result<i32> {
    let usage = "usage: pg-spawnd session watchdog-writer-spec WRITER_NAME SESSION_ID CWD";
    let [name, id, cwd] = args else {
        eprintln!("{usage}");
        return Ok(2);
    };
    let cwd = Path::new(cwd);
    if name == "writer"
        || role_of(name) != "writer"
        || !name.as_bytes().last().is_some_and(u8::is_ascii_digit)
        || !valid_id(id)
        || !cwd.is_absolute()
    {
        eprintln!("{usage}");
        return Ok(2);
    }
    let spec = policy::load(&paths.session_spec(name)).filter(|spec| {
        spec["session_name"] == name.as_str()
            && spec["session_id"] == id.as_str()
            && spec["cwd"]
                .as_str()
                .map(Path::new)
                .is_some_and(|path| path.is_absolute() && resolve(path) == resolve(cwd))
    });
    writeln!(
        out,
        "{}",
        json!({"spec": spec, "allow_younger_replacement": false})
    )?;
    Ok(0)
}
