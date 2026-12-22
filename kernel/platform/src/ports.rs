//! Which TCP ports the programs of this machine listen on (macOS).

/// Every local TCP port some program listens on now, whoever runs it, sorted. An error
/// when the list cannot be read whole: a caller that closes those ports must then open
/// none. `netstat`, not `lsof`, which only shows an ordinary user their own programs.
#[cfg(target_os = "macos")]
pub fn listening_ports() -> Result<Vec<u16>, String> {
    let mut command = std::process::Command::new("/usr/sbin/netstat");
    command.args(["-a", "-n", "-p", "tcp"]).env_clear();
    crate::shell_path::output_within(command, std::time::Duration::from_secs(5))
        .ok_or_else(|| "netstat did not answer".to_owned())
        .and_then(|table| parse(&table))
}

/// The ports of `netstat -anp tcp`, whose local address is `<address>.<port>`.
#[cfg(any(target_os = "macos", test))]
fn parse(table: &str) -> Result<Vec<u16>, String> {
    let mut titled = false;
    let mut ports = Vec::new();
    for line in table.lines() {
        titled |= line.starts_with("Proto") && line.contains("Local Address");
        let mut columns = line.split_whitespace();
        if !columns.clone().next_back().is_some_and(|s| s == "LISTEN") {
            continue;
        }
        let port = columns
            .nth(3)
            .and_then(|address| address.rsplit_once('.'))
            .and_then(|(_, port)| port.parse().ok())
            .ok_or("netstat printed a line it could not be read from")?;
        ports.push(port);
    }
    if !titled {
        return Err("netstat printed no table".into());
    }
    ports.sort_unstable();
    ports.dedup();
    Ok(ports)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "Active Internet connections (including servers)\n\
        Proto Recv-Q Send-Q  Local Address          Foreign Address        (state)    \n\
        tcp4       0      0  127.0.0.1.60888        *.*                    LISTEN     \n\
        tcp46      0      0  *.5432                 *.*                    LISTEN     \n\
        tcp4       0      0  *.5432                 *.*                    LISTEN     \n\
        tcp6       0      0  ::1.5173               *.*                    LISTEN     \n\
        tcp4       0      0  192.168.1.10.52011     17.1.2.3.443           ESTABLISHED\n";

    #[test]
    fn a_table_gives_each_listening_port_once_and_a_doubt_gives_none() {
        assert_eq!(parse(TABLE).unwrap(), [5173, 5432, 60888]);
        // A line that cannot be read hides a port: no list at all.
        assert!(parse(&TABLE.replace("::1.5173", "::1.http")).is_err());
        assert!(parse("").is_err() && parse("netstat: sysctl: denied").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_listener_of_this_machine_is_in_the_list() {
        let held = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = held.local_addr().unwrap().port();
        assert!(listening_ports().unwrap().contains(&port));
    }
}
