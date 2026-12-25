use std::io::Read as _;
use std::path::Path;
use std::process::ExitCode;

use terrula::mcp;
use terrula::pipeline::Session;

const USAGE: &str = "terrula - a small GIS engine for AI agents

  terrula info FILE [FIELDS] [crs=EPSG:n]   summary of a map file
  terrula run 'PIPELINE'                    run a pipeline (`-` reads stdin)
  terrula mcp [FOLDER]                      MCP server limited to FOLDER (default: current)
";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let result = match args.as_slice() {
        ["info", file, rest @ ..] => {
            let crs = rest.iter().find_map(|a| a.strip_prefix("crs="));
            let only: Vec<String> = rest
                .iter()
                .filter(|a| !a.starts_with("crs="))
                .flat_map(|a| a.split(','))
                .map(str::to_string)
                .collect();
            Session::new(None)
                .and_then(|s| s.info(file, &only, crs))
                .map_err(|e| format!("error: {e}"))
        }
        ["run", "-"] => {
            let mut src = String::new();
            std::io::stdin()
                .read_to_string(&mut src)
                .map_err(|e| format!("error: {e}"))
                .and_then(|_| Session::new(None)?.run(&src))
        }
        ["run", src] => Session::new(None).and_then(|s| s.run(src)),
        ["mcp"] => mcp::serve(Path::new(".")).map(|()| String::new()),
        ["mcp", dir] => mcp::serve(Path::new(dir)).map(|()| String::new()),
        ["--version" | "-V"] => Ok(format!("terrula {}\n", env!("CARGO_PKG_VERSION"))),
        [] | ["help" | "--help" | "-h"] => Ok(format!("{USAGE}\n{}\n", mcp::GUIDE)),
        _ => {
            eprint!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}", e.trim_end());
            ExitCode::FAILURE
        }
    }
}
