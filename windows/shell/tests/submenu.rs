#[test]
fn submenu_matches_voidzip_actions() {
    assert_eq!(
        voidzip_shell::submenu_entries(),
        [
            ("打开压缩界面", "--compress-ui"),
            ("压缩为 ZIP", "--compress-zip"),
            ("压缩为 7Z", "--compress-7z"),
            ("压缩为最小", "--compress-min"),
        ]
    );
}

#[test]
fn disabled_commands_are_omitted_from_the_submenu() {
    assert_eq!(
        voidzip_shell::visible_submenu_entries([true, false, true, false]),
        vec![
            ("打开压缩界面", "--compress-ui"),
            ("压缩为 7Z", "--compress-7z"),
        ]
    );
}
