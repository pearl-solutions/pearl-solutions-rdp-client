use super::*;
use domain::FtpSecurity;
use std::fs;

fn inspect(extension: &str, data: &[u8]) -> BulkPreview {
    let dir = tempfile::tempdir().expect("directory");
    let file = dir.path().join(format!("Lab.{extension}"));
    fs::write(&file, data).expect("write fixture");
    preview(&[file], &[]).expect("preview")
}

#[test]
fn utf16_rdp_reads_only_supported_settings() {
    let text = "full address:s:[2001:db8::1]:3391\r\nusername:s:user\r\ndomain:s:TEST\r\ndesktopwidth:i:1600\r\ndesktopheight:i:900\r\nredirectclipboard:i:1\r\naudiomode:i:0\r\ngatewayhostname:s:unused.example.test\r\nalternate shell:s:ignored\r\n";
    for little in [true, false] {
        let bytes: Vec<_> = "\u{feff}"
            .encode_utf16()
            .chain(text.encode_utf16())
            .flat_map(|u| if little { u.to_le_bytes() } else { u.to_be_bytes() })
            .collect();
        let p = inspect("RDP", &bytes).into_profiles(&[]).pop().expect("RDP");
        assert_eq!(p.name, "Lab");
        assert_eq!(p.host, "2001:db8::1");
        assert_eq!(p.port, 3391);
        assert_eq!(p.username, "user");
        assert!(!p.has_saved_secret);
        let ConnectionOptions::Rdp(options) = p.options else {
            panic!("RDP")
        };
        assert_eq!(options.domain.as_deref(), Some("TEST"));
        assert_eq!((options.width, options.height), (1600, 900));
        assert!(options.gateway.is_none());
        assert!(
            !options.audio && !options.clipboard && !options.clipboard_files && !options.graphics_pipeline
        );
    }
}

#[test]
fn rdp_invalid_data_and_credential_fields_are_rejected_without_echoing_input() {
    for record in [
        "",
        "not a record",
        "full address:s:bad host",
        "full address:i:42",
        "full address:s:host:0",
        "full address:s:[invalid]:3389",
        "full address:s:host:65536",
        "full address:s:host:3391\nserver port:i:3389",
        "full address:s:host\nFULL ADDRESS:s:other",
        "full address:s:host\npassword 51:b:untrusted",
        "full address:s:host\ndesktopheight:i:0",
        "full address:s:host\0",
        &format!("full address:s:host\nignored:s:{}", "a".repeat(MAX_LINE_BYTES)),
    ] {
        let preview = inspect("rdp", record.as_bytes());
        let RowStatus::Invalid(reason) = &preview.rows()[0].status else {
            panic!("invalid RDP accepted")
        };
        assert!(!reason.contains("untrusted"));
    }
    for bytes in [&[0xff, 0xfe, 0][..], &[0xfe, 0xff, 0xd8, 0x00], &[0xff, 0x00]] {
        assert_eq!(inspect("rdp", bytes).ready(), 0);
    }
}

#[test]
fn csv_imports_valid_records_and_marks_duplicate_accounts() {
    let data = "\u{feff}host,port,username,name,protocol,domain\r\n\
        a.example.test,,user,\"Test, \"\"A\"\"\",rdp,TEST\r\n\
        A.EXAMPLE.TEST.,3389,USER,Copy,RDP,test\r\n\
        a.example.test,,user,Other,SSH,\r\n\
        a.example.test,,User,Second,SSH,\r\n\
        a.example.test,,user,Files,ftp,\r\n\
        a.example.test,0,user,Zero,ssh,\r\n\
        invalid host,,,,,\r\n\
        a.example.test,,user,Local,local,\r\n";
    let p = inspect("csv", data.as_bytes());
    assert_eq!((p.ready(), p.duplicates(), p.rows().len()), (4, 1, 8));
    assert_eq!(p.rows()[5].line, Some(7));
    let profiles = p.into_profiles(&[]);
    assert_eq!(profiles[0].name, "Test, \"A\"");
    assert_eq!(profiles[1].port, 22);
    assert_eq!(profiles[3].port, 21);
    let ConnectionOptions::Ftp(ftp) = &profiles[3].options else {
        panic!("FTPS")
    };
    assert_eq!(ftp.security, FtpSecurity::ExplicitTls);
}

#[test]
fn csv_rejects_bad_headers_quotes_and_oversized_records() {
    for data in [
        "",
        "host",
        "name\nunused",
        "host,HOST\na,b",
        "host,password\na,untrusted",
        "host,name\na,\"unclosed\nb,c",
        "host,name\na,\"quoted\"after",
        "host,name\na,extra,column",
        "host\ninva\0lid",
        &format!("host\n{}", "x".repeat(MAX_LINE_BYTES + 1)),
    ] {
        let p = inspect("csv", data.as_bytes());
        assert_eq!(p.ready(), 0);
        let RowStatus::Invalid(message) = &p.rows()[0].status else {
            panic!("invalid CSV accepted")
        };
        assert!(!message.contains("untrusted"));
    }
}

#[test]
fn limits_are_shared_by_the_whole_selection() {
    let dir = tempfile::tempdir().expect("directory");
    let file = dir.path().join("input.csv");
    fs::write(&file, vec![b'x'; MAX_IMPORT_BYTES / 2 + 1]).expect("write");
    assert!(matches!(
        preview(&[file.clone(), file.clone()], &[]),
        Err(ImportError::TooLarge)
    ));
    fs::write(&file, format!("host\n{}", "a\n".repeat(MAX_PROFILES + 1))).expect("write");
    assert!(matches!(
        preview(std::slice::from_ref(&file), &[]),
        Err(ImportError::TooManyEntries)
    ));
    assert!(preview(&vec![file; MAX_FILES + 1], &[]).is_err());
    assert!(preview(&[], &[]).is_err());
    assert!(preview(&[dir.path().join("file.json")], &[]).is_err());
}
