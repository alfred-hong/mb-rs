use crate::script::{Expect, Values, parse_script};

/// The example of the ModScan32 manual, without most comments.
const MANUAL: &str = "\
//
// TEST NAME, NODE, FUNCTION, ADDRESS, LENGTH, DATA, CONTROL CODE
//
Preset Multiple Coils,1,15,100,20,0xAAAAA,T
Verify Coil Status,1,1,100,20,0xAAAAA,T
Verify Input Status,1,2,100,100,0,D
Test Exception 2,1,3,100,1000,0,2
Invalid Request,1,1,100,1,0,C
Query Device 73,73,1,1,1,0,R
Write Floats,1,16,100,6,1.00,\\
,2.00,3.00,,,,T
Read Floats,1,3,100,6,1.00,\\
,2.00,3.00,,,,T
// END OF SCRIPT
end
anything after the end is ignored
";

#[test]
fn the_manual_example_is_understood() {
    let tests = parse_script(MANUAL).unwrap();
    let expected: Vec<Expect> = tests.iter().map(|test| test.expect).collect();
    use Expect::*;
    assert_eq!(
        expected,
        [
            Data,
            Data,
            Quantity,
            Exception(2),
            BadCrc,
            Silence,
            Data,
            Data
        ]
    );
    assert_eq!(
        (tests[0].line, tests[0].address, tests[0].length),
        (4, 99, 20)
    );
    let alternating: Vec<bool> = (0..20).map(|bit| bit % 2 == 1).collect();
    assert_eq!(tests[0].values, Values::Bits(alternating));
    assert_eq!(tests[3].values, Values::Ignored);
    assert_eq!(tests[5].node, 73);
    let floats = Values::Words(vec![0x3F80, 0, 0x4000, 0, 0x4040, 0]);
    assert_eq!((&tests[6].values, &tests[7].values), (&floats, &floats));
    assert_eq!(tests[7].line, 12);
}

fn words(length: u16, data: &str) -> Result<Vec<u16>, String> {
    let script = format!("x,1,16,1,{length},{data},T");
    match parse_script(&script)
        .map_err(|err| err.to_string())?
        .remove(0)
        .values
    {
        Values::Words(words) => Ok(words),
        other => panic!("{other:?}"),
    }
}

#[test]
fn length_decides_how_many_registers_an_integer_fills() {
    assert_eq!(words(1, "0x1234").unwrap(), [0x1234]);
    assert_eq!(words(2, "0x12345678").unwrap(), [0x1234, 0x5678]);
    assert_eq!(words(2, "5,-1").unwrap(), [5, 0xFFFF]);
    assert_eq!(words(3, "1.0,7").unwrap(), [0x3F80, 0, 7]);
    assert_eq!(words(4, "1.0,7").unwrap(), [0x3F80, 0, 0, 7]);
    assert!(words(1, "65536").unwrap_err().contains("one register"));
    assert!(words(3, "1").unwrap_err().contains("do not fill 3"));
}

#[test]
fn a_bad_line_is_reported_with_its_number() {
    for (line, reason) in [
        ("a,1,3,1,1", "7 fields"),
        ("a,256,3,1,1,0,T", "node '256'"),
        ("a,1,7,1,1,0,T", "function 7"),
        ("a,1,3,0,1,0,T", "address '0'"),
        ("a,1,3,1,1,0,X", "control code 'X'"),
        ("a,1,3,1,1,five,T", "data 'five'"),
        ("a,1,16,1,124,0,3", "1-123"),
        ("a,1,6,1,2,0,T", "1-1 points"),
        ("a,1,1,1,2,4,T", "bits set after 2"),
        ("a,1,1,1,33,1,T", "not enough"),
        ("a,1,16,1,4,1.0,\\", "continuation line is missing"),
    ] {
        let error = parse_script(&format!("// comment\n{line}\n")).unwrap_err();
        let error = error.to_string();
        assert!(
            error.starts_with("line 2: ") && error.contains(reason),
            "{error}"
        );
    }
    assert!(parse_script("// nothing\nend\n").is_err());
}
