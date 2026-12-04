// Copyright 2020 - developers of the `grammers` project.
// Copyright 2021 - developers of the `tdlib-rs` project.
// Copyright 2024 - developers of the `tgt` and `tdlib-rs` projects.
//
// Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or
// https://www.apache.org/licenses/LICENSE-2.0> or the MIT license
// <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your
// option. This file may not be copied, modified, or distributed
// except according to those terms.

//! This module gathers all the code generation submodules and coordinates
//! them, feeding them the right data.
mod enums;
mod functions;
mod metadata;
mod rustifier;
mod types;

use std::io::{self, Write};
use tdlib_rs_parser::tl::{Definition, Type};

/// Don't generate types for definitions of this type,
/// since they are "core" types and treated differently.
const SPECIAL_CASED_TYPES: [&str; 6] = ["Bool", "Bytes", "Int32", "Int53", "Int64", "Ok"];

fn ignore_type(ty: &Type) -> bool {
    SPECIAL_CASED_TYPES.iter().any(|&x| x == ty.name)
}

pub fn generate_rust_code(
    file: &mut impl Write,
    definitions: &[Definition],
    gen_bots_only_api: bool,
) -> io::Result<()> {
    write!(
        file,
        "\
         // Copyright 2020 - developers of the `grammers` project.\n\
         // Copyright 2021 - developers of the `tdlib-rs` project.\n\
         // Copyright 2024 - developers of the `tgt` and `tdlib-rs` projects.\n\
         //\n\
         // Licensed under the Apache License, Version 2.0 <LICENSE-APACHE or\n\
         // https://www.apache.org/licenses/LICENSE-2.0> or the MIT license\n\
         // <LICENSE-MIT or https://opensource.org/licenses/MIT>, at your\n\
         // option. This file may not be copied, modified, or distributed\n\
         // except according to those terms.\n\
         "
    )?;

    let metadata = metadata::Metadata::new(definitions);
    types::write_types_mod(file, definitions, &metadata, gen_bots_only_api)?;
    enums::write_enums_mod(file, definitions, &metadata, gen_bots_only_api)?;
    functions::write_functions_mod(file, definitions, &metadata, gen_bots_only_api)?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tdlib_rs_parser::parse_tl_file;

    /// A response that cannot be decoded must come back as an `Err`, never abort the app.
    #[test]
    fn generated_functions_never_unwrap_a_response() {
        let tl = "\
            error code:int32 message:string = Error;\n\
            user id:int53 = User;\n\
            ---functions---\n\
            getMe = User;\n\
            close = Ok;\n";
        let definitions = parse_tl_file(tl.to_string())
            .collect::<Result<Vec<_>, _>>()
            .expect("the definitions parse");
        let mut out = Vec::new();
        generate_rust_code(&mut out, &definitions, false).expect("generation succeeds");
        let code = String::from_utf8(out).expect("generated code is utf-8");

        let functions = &code[code.find("pub mod functions").expect("a functions module")..];
        assert!(functions.contains("pub async fn get_me"));
        assert!(!functions.contains("unwrap()"), "{functions}");
        assert!(functions.contains("Failed to decode the response"));
        assert!(functions.contains("Failed to decode the error response"));
    }
}
