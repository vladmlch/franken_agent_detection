use franken_agent_sqlite::stat_sqlite_container_header;

#[test]
fn probe_accepts_exact_complete_header_from_real_database() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("native.db");
    {
        let connection = rusqlite::Connection::open(&db).unwrap();
        connection
            .execute_batch("CREATE TABLE t(v INTEGER);")
            .unwrap();
    }
    let bytes = std::fs::read(&db).unwrap();
    let p = dir.path().join("header.db");
    for length in [99, 100, 101] {
        std::fs::write(&p, &bytes[..length]).unwrap();
        let result = stat_sqlite_container_header(&p).unwrap().unwrap();
        assert_eq!(result.db_size, length as u64);
        assert_eq!(
            result.db_header_valid,
            length >= 100,
            "N96-FAD-093 complete header capacity {length}"
        );
    }
}
