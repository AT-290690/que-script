static unsigned long long q_rc_allocations, q_rc_deallocations, q_rc_peak_live;
static unsigned long long q_rc_retains, q_rc_releases, q_rc_records, q_rc_closures;

static void q_rc_alloc(void) {
    unsigned long long live = ++q_rc_allocations - q_rc_deallocations;
    if (live > q_rc_peak_live) q_rc_peak_live = live;
}

static void q_rc_report(void) {
    fprintf(stderr, "QUE_RC {\"allocations\":%llu,\"deallocations\":%llu,"
            "\"retains\":%llu,\"releases\":%llu,\"peak_live\":%llu,\"live\":%llu,"
            "\"by_type\":{\"vector\":%llu,\"closure\":%llu,\"record\":%llu}}\n",
            q_rc_allocations, q_rc_deallocations, q_rc_retains, q_rc_releases,
            q_rc_peak_live, q_rc_allocations - q_rc_deallocations,
            q_rc_allocations - q_rc_closures - q_rc_records, q_rc_closures, q_rc_records);
}
