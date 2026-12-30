// Managed-object counters are independent of the allocator's raw block statistics.
use std::fmt::Write;

pub(super) fn runtime() -> String {
    let mut wat = String::new();
    let mut report = String::from("QUE_RC {");
    let mut stores = String::new();
    for name in [
        "allocations",
        "deallocations",
        "retains",
        "releases",
        "peak_live",
        "live",
        "vector",
        "closure",
        "record",
    ] {
        writeln!(wat, "  (global $rc_{name} (mut i64) (i64.const 0))").unwrap();
        if name != "allocations" {
            report.push(',');
        }
        if name == "vector" {
            report.push_str("\"by_type\":{");
        }
        // Right-align decimal digits in a 20-byte JSON whitespace field.
        write!(report, "\"{name}\":{:20}", "").unwrap();
        let last = 12 + report.len() - 1;
        writeln!(
            stores,
            "    local.get $buf i32.const {last} i32.add global.get $rc_{name} call $__rc_digits"
        )
        .unwrap();
    }
    report.push_str("}}");
    let len = report.len() + 1;
    let template = report.replace('"', "\\22");
    for kind in ["vector", "closure", "record"] {
        writeln!(
            wat,
            "  (func $__rc_new_{kind}
    global.get $rc_{kind} i64.const 1 i64.add global.set $rc_{kind}
    call $__rc_alloc)"
        )
        .unwrap();
    }
    let size = len + 12;
    write!(wat, r#"
  (func $__rc_alloc
    global.get $rc_allocations i64.const 1 i64.add global.set $rc_allocations
    global.get $rc_live i64.const 1 i64.add global.set $rc_live
    global.get $rc_live global.get $rc_peak_live i64.gt_u
    if global.get $rc_live global.set $rc_peak_live end)
  (func $__rc_free
    global.get $rc_deallocations i64.const 1 i64.add global.set $rc_deallocations
    global.get $rc_live i64.const 1 i64.sub global.set $rc_live)
  (func $__rc_retain
    global.get $rc_retains i64.const 1 i64.add global.set $rc_retains)
  (func $__rc_release
    global.get $rc_releases i64.const 1 i64.add global.set $rc_releases)
  (data $__rc_template "{template}\0a")
  (func $__rc_digits (param $end i32) (param $n i64)
    loop $next
      local.get $end local.get $n i64.const 10 i64.rem_u i32.wrap_i64 i32.const 48 i32.add i32.store8
      local.get $end i32.const 1 i32.sub local.set $end
      local.get $n i64.const 10 i64.div_u local.tee $n i64.const 0 i64.ne br_if $next
    end)
  (func $__rc_report (local $buf i32)
    ;; A WASI iovec and bytes-written slot precede the report in raw scratch space.
    i32.const {size} call $alloc local.set $buf
    local.get $buf local.get $buf i32.const 12 i32.add i32.store
    local.get $buf i32.const {len} i32.store offset=4
    local.get $buf i32.const 12 i32.add i32.const 0 i32.const {len} memory.init $__rc_template
{stores}
    i32.const 2 local.get $buf i32.const 1 local.get $buf i32.const 8 i32.add call $__wasi_fd_write drop
    local.get $buf call $free drop)
"#).unwrap();
    wat
}
