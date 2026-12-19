// SPDX-License-Identifier: GPL-3.0-or-later
#![forbid(unsafe_code)]

use systemd_tmpfiles::{parse_conf, render_conf};

#[test]
fn tmpfiles_parse_and_render_roundtrip() {
    // Arrange
    let text = "d /run/sigmaos 0755 root root - -\n";

    // Act
    let lines = parse_conf(text).expect("parse tmpfiles");
    let rendered = render_conf(&lines);

    // Assert
    assert_eq!(lines.len(), 1);
    assert!(rendered.contains("/run/sigmaos"));
}
