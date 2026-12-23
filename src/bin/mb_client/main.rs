mod actions;
mod address;
mod ascii;
mod ascii_link;
mod cli;
mod decode;
mod link;
mod output;
mod rtu;
mod script;
mod serial;
mod session;
mod table;
mod trace;
mod udp;
mod values;

use tokio_modbus::client::{Reader, Writer};

use actions::{area_style, ensure_write_coil_count, ensure_write_register_count, reject_readonly};
use cli::{Cli, Command, ReadArea, WriteArea, parse_hex_payload};
use decode::ensure_decode_flags;
use session::{
    Access, connect_to_modbus, each_read, modbus_operation_with_timeout, transport_retries,
};
use table::{print_coil_table, print_register_table, write_coil_table};
use values::{Encoding, PLAIN_WORDS, save_values};

use std::io::Write;

use clap::{CommandFactory, Parser};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let text = err.to_string();
            eprint!("{text}");
            if connection_flag_before_command(&text) {
                eprintln!(
                    "Put connection and station flags after the command, for example: mb_client read holding --ip 127.0.0.1 --unit 1 --address 0"
                );
            }
            std::process::exit(err.exit_code());
        }
    };

    match cli.cmd {
        Command::Read { area } => match area {
            ReadArea::Coil {
                start,
                qty,
                save_values: save_path,
                common,
                timing,
            } => {
                let mut client = connect_to_modbus(&common, Access::Read).await?;
                each_read(&timing, async || {
                    let coils = modbus_operation_with_timeout(
                        async || client.read_coils(start, qty).await,
                        "read coils",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    if let Some(path) = &save_path {
                        let heading = format!(
                            "{qty} coil(s) from address {start}, station {}",
                            common.station()
                        );
                        save_values(path, &heading, coils.iter().map(|on| u16::from(*on)))?;
                    }
                    let mut frame = format!(
                        "Read {} coil(s) (Modbus address: {}):\n",
                        coils.len(),
                        common.station()
                    );
                    write_coil_table(&mut frame, &coils, start, area_style(common.notation, 0));
                    Ok(frame)
                })
                .await?;
            }
            ReadArea::Discrete {
                start,
                qty,
                common,
                timing,
            } => {
                let mut client = connect_to_modbus(&common, Access::Read).await?;
                each_read(&timing, async || {
                    let inputs = modbus_operation_with_timeout(
                        async || client.read_discrete_inputs(start, qty).await,
                        "read discrete inputs",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    let mut frame = format!(
                        "Read {} discrete input(s) (Modbus address: {}):\n",
                        inputs.len(),
                        common.station()
                    );
                    write_coil_table(&mut frame, &inputs, start, area_style(common.notation, 1));
                    Ok(frame)
                })
                .await?;
            }
            ReadArea::Holding {
                start,
                qty,
                save_values: save_path,
                decode,
                common,
                timing,
            } => {
                ensure_decode_flags(&decode)?;
                let mut client = connect_to_modbus(&common, Access::Read).await?;
                each_read(&timing, async || {
                    let registers = modbus_operation_with_timeout(
                        async || client.read_holding_registers(start, qty).await,
                        "read holding registers",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    if let Some(path) = &save_path {
                        let heading = format!(
                            "{qty} holding register(s) from address {start}, station {}",
                            common.station()
                        );
                        save_values(path, &heading, registers.iter().copied())?;
                    }
                    let mut frame = format!(
                        "Read {} holding register(s) (Modbus address: {}):\n",
                        registers.len(),
                        common.station()
                    );
                    decode::write_words(
                        &mut frame,
                        &registers,
                        start,
                        common.verbose,
                        &decode,
                        area_style(common.notation, 4),
                    )?;
                    Ok(frame)
                })
                .await?;
            }
            ReadArea::Input {
                start,
                qty,
                decode,
                common,
                timing,
            } => {
                ensure_decode_flags(&decode)?;
                let mut client = connect_to_modbus(&common, Access::Read).await?;
                each_read(&timing, async || {
                    let registers = modbus_operation_with_timeout(
                        async || client.read_input_registers(start, qty).await,
                        "read input registers",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    let mut frame = format!(
                        "Read {} input register(s) (Modbus address: {}):\n",
                        registers.len(),
                        common.station()
                    );
                    decode::write_words(
                        &mut frame,
                        &registers,
                        start,
                        common.verbose,
                        &decode,
                        area_style(common.notation, 3),
                    )?;
                    Ok(frame)
                })
                .await?;
            }
            ReadArea::ExceptionStatus { common, timing } => {
                actions::read_exception_status(&common, &timing).await?
            }
            ReadArea::EventCounter { common, timing } => {
                actions::read_event_counter(&common, &timing).await?
            }
            ReadArea::EventLog { common, timing } => {
                actions::read_event_log(&common, &timing).await?
            }
            ReadArea::ServerId { common, timing } => {
                actions::read_server_id(&common, &timing).await?
            }
            ReadArea::Fifo {
                start,
                decode,
                common,
                timing,
            } => actions::read_fifo(&common, start, &decode, &timing).await?,
            ReadArea::File {
                groups,
                decode,
                common,
                timing,
            } => actions::read_file(&common, &groups, &decode, &timing).await?,
            ReadArea::DeviceId {
                code,
                object,
                common,
                timing,
            } => actions::read_device_id(&common, code, object, &timing).await?,
        },

        Command::Write { area } => match area {
            WriteArea::Coil {
                start,
                source,
                multiple,
                common,
            } => {
                let values = PLAIN_WORDS.source_registers(&source)?;
                ensure_write_coil_count(values.len())?;
                let mut client = connect_to_modbus(&common, Access::Write).await?;

                // Convert u16 values to bool values (0 = false, non-zero = true)
                let bool_values: Vec<bool> = values.iter().map(|&v| v != 0).collect();

                if bool_values.len() == 1 && !multiple {
                    // Single coil write (FC 5)
                    modbus_operation_with_timeout(
                        async || client.write_single_coil(start, bool_values[0]).await,
                        "write coil",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    println!(
                        "Wrote coil at address {start} with value {} (Modbus address: {})",
                        if bool_values[0] { "ON" } else { "OFF" },
                        common.station()
                    );
                } else {
                    // Multiple coils write (FC 15)
                    modbus_operation_with_timeout(
                        async || client.write_multiple_coils(start, &bool_values).await,
                        "write coils",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    println!(
                        "Wrote {} coil(s) starting at address {} (Modbus address: {})",
                        bool_values.len(),
                        start,
                        common.station()
                    );
                    print_coil_table(&bool_values, start, area_style(common.notation, 0));
                }
            }
            WriteArea::Holding {
                start,
                source,
                encode,
                multiple,
                common,
            } => {
                let encoding = Encoding {
                    format: encode.format,
                    order: encode.order,
                    swap_bytes: encode.swap_bytes,
                };
                encoding.ensure_flags()?;
                let values = encoding.source_registers(&source)?;
                ensure_write_register_count(values.len())?;
                let mut client = connect_to_modbus(&common, Access::Write).await?;

                if values.len() == 1 && !multiple {
                    // Single register write (FC 6)
                    modbus_operation_with_timeout(
                        async || client.write_single_register(start, values[0]).await,
                        "write register",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    if common.verbose {
                        println!(
                            "Wrote holding register at address {} with value {} (0x{:04X}) (Modbus address: {})",
                            start,
                            values[0],
                            values[0],
                            common.station()
                        );
                    } else {
                        println!(
                            "Wrote holding register at address {} with value {} (Modbus address: {})",
                            start,
                            values[0],
                            common.station()
                        );
                    }
                } else {
                    // Multiple registers write (FC 16)
                    modbus_operation_with_timeout(
                        async || client.write_multiple_registers(start, &values).await,
                        "write registers",
                        common.response_timeout,
                        transport_retries(&common),
                    )
                    .await?;
                    println!(
                        "Wrote {} holding register(s) starting at address {} (Modbus address: {})",
                        values.len(),
                        start,
                        common.station()
                    );
                    print_register_table(
                        &values,
                        start,
                        common.verbose,
                        area_style(common.notation, 4),
                    );
                }
            }
            WriteArea::Mask {
                start,
                and_mask,
                or_mask,
                common,
            } => actions::write_mask(&common, start, and_mask, or_mask).await?,
            WriteArea::File { groups, common } => actions::write_file(&common, &groups).await?,
            WriteArea::Discrete {
                start,
                values,
                common: _,
            } => {
                let _ = (start, values);
                return Err(reject_readonly(
                    "Discrete inputs (1XXXX)",
                    "mb_client read discrete",
                ));
            }
            WriteArea::Input {
                start,
                values,
                common: _,
            } => {
                let _ = (start, values);
                return Err(reject_readonly(
                    "Input registers (3XXXX)",
                    "mb_client read input",
                ));
            }
        },

        Command::Diagnostics { sub, data, common } => {
            actions::diagnostics(&common, sub, data).await?;
        }
        Command::Raw {
            function,
            data,
            common,
        } => {
            let bytes = parse_hex_payload(&data)?;
            let response = actions::raw_request(&common, function, &bytes).await?;
            println!("{response:?}");
        }
        Command::ReadWrite {
            read_addr,
            read_qty,
            start,
            values,
            encode,
            decode,
            common,
        } => {
            actions::read_write(
                &common, read_addr, read_qty, start, &values, encode, &decode,
            )
            .await?
        }
        Command::Script {
            file,
            repeat,
            log,
            common,
        } => script::run(&file, repeat, log.as_deref(), &common).await?,
        Command::Completions { shell } => {
            let mut command = Cli::command();
            write_completions(shell, &mut command, "mb_client")?;
        }
    }

    Ok(())
}

/// Write a completion script. A closed pipe is a normal end, not a panic.
fn write_completions(
    shell: clap_complete::Shell,
    command: &mut clap::Command,
    bin_name: &str,
) -> anyhow::Result<()> {
    let mut script = Vec::new();
    clap_complete::generate(shell, command, bin_name, &mut script);
    let mut out = std::io::stdout().lock();
    match std::io::Write::write_all(&mut out, &script).and_then(|()| out.flush()) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        Err(err) => Err(err.into()),
    }
}

/// Clap reports a flag used before the subcommand as an unexpected argument.
fn connection_flag_before_command(text: &str) -> bool {
    if !text.contains("unexpected argument") {
        return false;
    }
    [
        "'--ip'",
        "'--device'",
        "'--port'",
        "'--udp'",
        "'--baud'",
        "'--parity'",
        "'--stop-bits'",
        "'--data-bits'",
        "'--flow-control'",
        "'--ascii'",
        "'--ascii-delimiter'",
        "'--unit'",
        "'--slave_id'",
        "'--unit_id'",
        "'--device_address'",
        "'--verbose'",
        "'-v'",
        "'--notation'",
        "'--response-timeout'",
        "'--retries'",
    ]
    .iter()
    .any(|flag| text.contains(flag))
}

#[cfg(test)]
#[path = "client_actions_tests.rs"]
mod client_actions_tests;

#[cfg(test)]
#[path = "client_cli_tests.rs"]
mod client_cli_tests;

#[cfg(test)]
#[path = "client_decode_tests.rs"]
mod client_decode_tests;

#[cfg(test)]
#[path = "client_link_tests.rs"]
mod client_link_tests;

#[cfg(test)]
#[path = "client_output_tests.rs"]
mod client_output_tests;

#[cfg(test)]
#[path = "client_retry_tests.rs"]
mod client_retry_tests;

#[cfg(test)]
#[path = "client_script_tests.rs"]
mod client_script_tests;

#[cfg(test)]
#[path = "client_table_tests.rs"]
mod client_table_tests;

#[cfg(test)]
#[path = "client_trace_tests.rs"]
mod client_trace_tests;

#[cfg(test)]
#[path = "client_values_tests.rs"]
mod client_values_tests;
