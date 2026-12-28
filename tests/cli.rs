use serde_json::{Value, json};
use std::{
    path::Path,
    process::{Command, Output},
};
use tempfile::TempDir;

fn git(repo: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Ada")
        .env("GIT_AUTHOR_EMAIL", "ada@example.org")
        .env("GIT_COMMITTER_NAME", "Bob")
        .env("GIT_COMMITTER_EMAIL", "bob@example.org")
        .env("GIT_AUTHOR_DATE", "2020-12-31T23:00:00-0500")
        .env("GIT_COMMITTER_DATE", "2021-01-01T04:00:01Z")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}
fn git_at(repo: &Path, args: &[&str], author: &str, email: &str, date: &str) {
    let output = Command::new("git")
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", author)
        .env("GIT_AUTHOR_EMAIL", email)
        .env("GIT_COMMITTER_NAME", author)
        .env("GIT_COMMITTER_EMAIL", email)
        .env("GIT_AUTHOR_DATE", date)
        .env("GIT_COMMITTER_DATE", date)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {:?}: {}",
        args,
        String::from_utf8_lossy(&output.stderr)
    );
}
fn repo() -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    git(tmp.path(), &["init", "-q", "-b", "main"]);
    tmp
}
fn run(repo: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_askgit"))
        .arg("--repo")
        .arg(repo)
        .args(args)
        .output()
        .unwrap()
}
fn query(repo: &Path, args: &[&str]) -> Value {
    let mut argv = vec!["--json"];
    argv.extend(args);
    let out = run(repo, &argv);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("valid JSON")
}
#[test]
fn schema_without_repository_and_empty_history() {
    let tmp = tempfile::tempdir().unwrap();
    let schema = query(tmp.path(), &["schema"]);
    assert_eq!(schema["tables"][0]["columns"].as_array().unwrap().len(), 11);
    let tmp = repo();
    let data = query(tmp.path(), &["select subject from commits"]);
    assert_eq!(data["rows"], json!([]));
    assert!(data["revision"].is_null());
    assert_eq!(data["columns"][0]["name"], "subject");
}
#[test]
fn full_record_and_projection() {
    let tmp = repo();
    let r = tmp.path();
    let message = format!("first 🦀\n\n_H:fake\n_aN:other\n{}", "x".repeat(70000));
    git(r, &["commit", "--allow-empty", "-m", &message]);
    let id = git(r, &["rev-parse", "HEAD"]);
    let result = query(r, &["select * from commits"]);
    let row = &result["rows"][0];
    assert_eq!(result["revision"], id);
    assert_eq!(row["commit_hash"], id);
    assert_eq!(row["author_name"], "Ada");
    assert_eq!(row["committer_email"], "bob@example.org");
    assert_eq!(row["parent_count"], 0);
    assert_eq!(row["authored_at"], "2021-01-01T04:00:00Z");
    assert_eq!(row["committed_at"], "2021-01-01T04:00:01Z");
    assert_eq!(row["message"], format!("{message}\n"));
    assert_eq!(row["subject"], "first 🦀");
    let years = query(
        r,
        &["select year(committed_at) as yr, year(authored_at) as ay from commits"],
    );
    assert_eq!(years["rows"], json!([{"yr":2021,"ay":2021}]));
    let out = run(r, &["select author_email from commits"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("ada@example.org"));
}
#[test]
fn merge_and_revision_scope() {
    let tmp = repo();
    let r = tmp.path();
    git(r, &["commit", "--allow-empty", "-m", "root"]);
    git(r, &["tag", "base"]);
    git(r, &["checkout", "-b", "side"]);
    git(r, &["commit", "--allow-empty", "-m", "side"]);
    git(r, &["checkout", "main"]);
    git(r, &["commit", "--allow-empty", "-m", "main"]);
    git(r, &["merge", "--no-ff", "side", "-m", "merge"]);
    let result = query(
        r,
        &[
            "--rev",
            "base..HEAD",
            "select parent_count, count(*) as n from commits group by 1 order by 1",
        ],
    );
    assert_eq!(
        result["rows"],
        json!([{"parent_count":1,"n":2},{"parent_count":2,"n":1}])
    );
    let counts = query(r, &["select count(*) as n from commits"]);
    assert_eq!(counts["rows"][0]["n"], 4);
    let cte = query(
        r,
        &[
            "with a as (select * from commits) select count(*) as n from a join commits using(commit_hash)",
        ],
    );
    assert_eq!(cte["rows"][0]["n"], 4);
    let first = query(
        r,
        &["select subject, null as missing, parent_count>1 as merged from commits limit 1;"],
    );
    assert_eq!(
        first["rows"],
        json!([{"subject":"merge","missing":null,"merged":true}])
    );
}
#[test]
fn invalid_input_fails_cleanly() {
    let tmp = repo();
    let r = tmp.path();
    git(r, &["commit", "--allow-empty", "-m", "root"]);
    for args in [
        vec!["--rev", "missing", "select * from commits"],
        vec!["--rev", "main...side", "select * from commits"],
        vec!["select bogus from commits"],
        vec!["select 1; select 2"],
        vec!["select * from read_csv('/etc/hosts')"],
        vec!["copy commits to 'out.csv'"],
    ] {
        let output = run(r, &args);
        assert!(!output.status.success(), "{args:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
        assert!(!output.stderr.is_empty());
    }
}

#[test]
fn multiple_chunks_and_early_limit() {
    use std::{io::Write, process::Stdio};
    let tmp = repo();
    let mut import = Command::new("git")
        .current_dir(tmp.path())
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = import.stdin.take().unwrap();
    for i in 0..3000 {
        writeln!(
            input,
            "commit refs/heads/main\ncommitter Ada <ada@example.org> {} +0000\ndata 4\n{i:04}\nM 100644 inline counter\ndata 4\n{i:04}\n",
            1500000000 + i
        )
        .unwrap();
    }
    drop(input);
    assert!(import.wait().unwrap().success());
    let result = query(
        tmp.path(),
        &[
            "SELECT count(*) AS n, count(distinct subject) AS distinct_n, sum(parent_count) AS edges FROM commits",
        ],
    );
    assert_eq!(
        result["rows"],
        json!([{"n":3000,"distinct_n":3000,"edges":2999}])
    );
    let edits = query(
        tmp.path(),
        &[
            "select count(*) n, count(old_hash) with_parent, sum(additions) added, sum(deletions) removed from changes",
        ],
    );
    assert_eq!(
        edits["rows"],
        json!([{"n":3000,"with_parent":2999,"added":3000,"removed":2999}])
    );
    let recent = query(tmp.path(), &["select path from changes limit 1"]);
    assert_eq!(recent["rows"], json!([{"path":"counter"}]));
    let first = query(tmp.path(), &["select subject from commits limit 2"]);
    assert_eq!(
        first["rows"],
        json!([{"subject":"2999"},{"subject":"2998"}])
    );
}

#[test]
fn changes_root_move_binary_and_unusual_names() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();
    let schema = query(r, &["schema"]);
    assert_eq!(
        schema["tables"][1]["primary_key"],
        json!(["commit_hash", "path"])
    );
    assert_eq!(
        query(r, &["select count(*) n from changes"])["rows"][0]["n"],
        0
    );
    let name = "\nname\twith\nlines";
    fs::write(r.join(name), "old\n").unwrap();
    fs::write(r.join("binary"), [0u8, 1, 2]).unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "add"]);
    let root = git(r, &["rev-parse", "HEAD"]);
    git(r, &["mv", name, "new"]);
    git(r, &["commit", "-m", "move"]);
    git(r, &["commit", "--allow-empty", "-m", "empty"]);
    let rows = query(r, &["SELECT * FROM changes ORDER BY path,status"]);
    let rows = rows["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[0]["path"], name);
    assert_eq!(rows[0]["status"], "A");
    assert!(rows[0]["parent_hash"].is_null());
    assert!(rows[0]["old_mode"].is_null());
    assert!(rows[0]["old_hash"].is_null());
    assert_eq!(rows[0]["new_mode"], "100644");
    assert_eq!(rows[0]["additions"], 1);
    assert_eq!(rows[1]["status"], "D");
    assert_eq!(rows[1]["parent_hash"], root);
    assert!(rows[1]["new_mode"].is_null());
    assert!(rows[1]["new_hash"].is_null());
    assert_eq!(rows[1]["deletions"], 1);
    assert_eq!(rows[2]["path"], "binary");
    assert!(rows[2]["additions"].is_null() && rows[2]["deletions"].is_null());
    assert_eq!(rows[3]["new_hash"], rows[1]["old_hash"]);
    for projection in [
        "path",
        "path, additions",
        "path, old_mode",
        "path, additions, status",
    ] {
        let res = query(
            r,
            &[
                "--rev",
                "HEAD~2..HEAD",
                &format!("select {projection} from changes order by path"),
            ],
        );
        let paths: Vec<_> = res["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["path"].clone())
            .collect();
        assert_eq!(paths, json!([name, "new"]).as_array().unwrap().to_owned());
    }
}

#[test]
fn changes_join_excludes_merges_and_keeps_modes() {
    let tmp = repo();
    let r = tmp.path();
    std::fs::write(r.join("a"), "a\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "init"]);
    git(r, &["checkout", "-b", "side"]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(r.join("a"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    git(r, &["update-index", "--chmod=+x", "a"]);
    git(r, &["commit", "-m", "chmod"]);
    git(r, &["checkout", "main"]);
    git(r, &["merge", "--no-ff", "--no-commit", "side"]);
    std::fs::write(r.join("only-merge"), "extra\n").unwrap();
    git(r, &["add", "only-merge"]);
    git(r, &["commit", "-m", "merge"]);
    let data = query(
        r,
        &[
            "select subject,status,new_mode,additions,deletions from commits join changes using(commit_hash) order by subject",
        ],
    );
    assert_eq!(
        data["rows"],
        json!([
            {"subject":"chmod","status":"M","new_mode":"100755","additions":0,"deletions":0},
            {"subject":"init","status":"A","new_mode":"100644","additions":1,"deletions":0}
        ])
    );
}

#[test]
fn changes_shallow_history_is_explicit() {
    let tmp = repo();
    let r = tmp.path();
    git(r, &["commit", "--allow-empty", "-m", "first"]);
    git(r, &["commit", "--allow-empty", "-m", "second"]);
    std::fs::write(
        r.join(".git/shallow"),
        format!("{}\n", git(r, &["rev-parse", "HEAD"])),
    )
    .unwrap();
    let out = run(r, &["select * from changes"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("shallow"));
    assert_eq!(
        query(r, &["select count(*) as n from commits"])["rows"][0]["n"],
        1
    );
}

#[test]
fn snapshot_schema_and_unborn_head() {
    let tmp = repo();
    let r = tmp.path();
    let schema = query(r, &["schema"]);
    for (index, name, key) in [(2, "files", "path"), (3, "refs", "ref_name")] {
        let table = &schema["tables"][index];
        assert_eq!(table["name"], name);
        assert_eq!(table["primary_key"], json!([key]));
        let data = query(r, &[&format!("select * from {name}")]);
        assert_eq!(data["rows"], json!([]));
        assert_eq!(data["columns"].as_array().unwrap().len(), 4);
        for i in 0..4 {
            assert_eq!(table["columns"][i]["name"], data["columns"][i]["name"]);
        }
    }
}

#[test]
fn files_at_tip_from_subdirectory_and_bare_repo() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();
    let odd = "sub/\nwith\ttab\n🦀";
    fs::create_dir(r.join("sub")).unwrap();
    fs::write(r.join(odd), "hello").unwrap();
    fs::write(r.join("outside"), "committed").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "base"]);
    let base = git(r, &["rev-parse", "HEAD"]);
    let blob = git(r, &["rev-parse", "HEAD:outside"]);
    let link = git(r, &["rev-parse", &format!("HEAD:{odd}")]);
    git(
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{base},vendor/pkg"),
        ],
    );
    git(
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{link},link"),
        ],
    );
    git(r, &["commit", "-m", "links"]);
    fs::write(r.join("outside"), "staged").unwrap();
    git(r, &["add", "outside"]);
    fs::write(r.join("untracked"), "ignore").unwrap();

    let snapshot = query(
        &r.join("sub"),
        &["--rev", "HEAD..HEAD", "select * from files order by path"],
    );
    assert_eq!(
        snapshot["rows"],
        json!([
            {"path":"link","mode":"120000","object_type":"blob","object_hash":link},
            {"path":"outside","mode":"100644","object_type":"blob","object_hash":blob},
            {"path":odd,"mode":"100644","object_type":"blob","object_hash":link},
            {"path":"vendor/pkg","mode":"160000","object_type":"commit","object_hash":base}
        ])
    );
    let bare = tempfile::tempdir().unwrap();
    git(
        r,
        &["clone", "--bare", "-q", ".", bare.path().to_str().unwrap()],
    );
    let old = query(
        bare.path(),
        &[
            "--rev",
            "HEAD..HEAD~1",
            "select path from files order by path",
        ],
    );
    assert_eq!(old["rows"], json!([{"path":"outside"},{"path":odd}]));
    assert_eq!(
        query(r, &["select count(*) n from files"])["rows"][0]["n"],
        4
    );
    assert_eq!(
        query(r, &["select path from files limit 1"])["rows"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn refs_peel_tags_and_preserve_out_of_range_targets() {
    let tmp = repo();
    let r = tmp.path();
    std::fs::write(r.join("a"), "text").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "base"]);
    let base = git(r, &["rev-parse", "HEAD"]);
    git(r, &["tag", "light"]);
    git(r, &["tag", "-a", "v1", "-m", "release"]);
    git(r, &["tag", "-a", "nested", "v1", "-m", "nested release"]);
    git(r, &["tag", "-a", "blob", "HEAD:a", "-m", "file"]);
    git(r, &["tag", "tree", "HEAD^{tree}"]);
    git(r, &["update-ref", "refs/remotes/upstream/main", "HEAD"]);
    git(r, &["commit", "--allow-empty", "-m", "next"]);
    let head = git(r, &["rev-parse", "HEAD"]);
    let rows = query(
        r,
        &["--rev", "HEAD~1", "select * from refs order by ref_name"],
    );
    let rows = rows["rows"].as_array().unwrap();
    assert_eq!(rows.len(), git(r, &["show-ref"]).lines().count());
    for row in rows {
        let name = row["ref_name"].as_str().unwrap();
        assert_eq!(row["object_hash"], git(r, &["rev-parse", name]));
        assert_eq!(row["object_type"], git(r, &["cat-file", "-t", name]));
        match name {
            "refs/heads/main" => assert_eq!(row["commit_hash"], head),
            "refs/tags/tree" | "refs/tags/blob" => assert!(row["commit_hash"].is_null()),
            _ => assert_eq!(row["commit_hash"], base),
        }
    }
    for col in ["ref_name", "object_hash", "object_type", "commit_hash"] {
        let data = query(r, &[&format!("select {col} from refs order by ref_name")]);
        for (i, row) in rows.iter().enumerate() {
            assert_eq!(data["rows"][i][col], row[col]);
        }
    }
    let data = query(
        r,
        &[
            "--rev",
            "light..HEAD",
            "select ref_name,subject from refs join commits using(commit_hash)",
        ],
    );
    assert_eq!(
        data["rows"],
        json!([{"ref_name":"refs/heads/main","subject":"next"}])
    );
}

#[test]
fn current_paths_exclude_removed_tests_and_include_tagged_history() {
    let tmp = repo();
    let r = tmp.path();
    for path in ["install.rb", "old_spec.rb", "install_spec.rb"] {
        std::fs::write(r.join(path), "first").unwrap();
    }
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "first"]);
    git(r, &["tag", "-a", "v1", "-m", "release"]);
    git(r, &["rm", "old_spec.rb"]);
    git(r, &["commit", "-m", "delete"]);
    let data = query(
        r,
        &[
            "select ref_name, subject, path from refs join commits using(commit_hash)
        join changes using(commit_hash) join files using(path)
        where ref_name like 'refs/tags/%' and ends_with(path, '_spec.rb')",
        ],
    );
    assert_eq!(
        data["rows"],
        json!([{"ref_name":"refs/tags/v1","subject":"first","path":"install_spec.rb"}])
    );
}

#[test]
fn repo_flag_ignores_git_dir_env_and_json_handles_pipe_and_git_errors() {
    use std::{io::Read, process::Stdio};
    let a = repo();
    let b = repo();
    git(a.path(), &["commit", "--allow-empty", "-m", "from-a"]);
    std::fs::write(b.path().join("f"), "hello\n").unwrap();
    git(b.path(), &["add", "."]);
    git(b.path(), &["commit", "-m", "from-b"]);

    let out = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .env("GIT_DIR", a.path().join(".git"))
        .args([
            "--repo",
            b.path().to_str().unwrap(),
            "--json",
            "select subject from commits",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    let data: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(data["rows"], json!([{"subject":"from-b"}]));

    // Closed stdout pipe while streaming JSON should exit cleanly with empty stderr.
    let mut child = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .args([
            "--repo",
            b.path().to_str().unwrap(),
            "--json",
            "select range as i, repeat('x', 500) as s from range(1000)",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut head = [0u8; 16];
    stdout.read_exact(&mut head).unwrap();
    drop(stdout);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success());
    assert!(output.stderr.is_empty());

    // A Git failure inside a scan must stay valid JSON on stderr and include Git's diagnostic.
    let tree = git(b.path(), &["rev-parse", "HEAD^{tree}"]);
    std::fs::remove_file(
        b.path()
            .join(".git/objects")
            .join(&tree[..2])
            .join(&tree[2..]),
    )
    .unwrap();
    let failed = run(b.path(), &["--json", "select path from changes"]);
    assert!(!failed.status.success());
    assert!(failed.stdout.is_empty());
    let err: Value = serde_json::from_slice(&failed.stderr).expect("single JSON error on stderr");
    assert!(err["error"].as_str().unwrap().contains(&tree));
}

#[test]
fn parents_edges_order_and_range_boundaries() {
    let tmp = repo();
    let r = tmp.path();
    assert_eq!(query(r, &["select * from parents"])["rows"], json!([]));
    git(r, &["commit", "--allow-empty", "-m", "root"]);
    let root = git(r, &["rev-parse", "HEAD"]);
    git(r, &["checkout", "-b", "side"]);
    git(r, &["commit", "--allow-empty", "-m", "side"]);
    let side = git(r, &["rev-parse", "HEAD"]);
    git(r, &["checkout", "main"]);
    git(r, &["commit", "--allow-empty", "-m", "main"]);
    let main_c = git(r, &["rev-parse", "HEAD"]);
    git(r, &["merge", "--no-ff", "side", "-m", "merge"]);
    let merge = git(r, &["rev-parse", "HEAD"]);

    // Root has 0 rows; merge has 2 ordered parents (1 = main, 2 = side).
    let rows = query(
        r,
        &["select * from parents order by commit_hash, parent_number"],
    )["rows"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(rows.len(), 4);
    let merge_edges = query(
        r,
        &[&format!(
            "select parent_number, parent_hash from parents where commit_hash = '{merge}' order by parent_number"
        )],
    );
    assert_eq!(
        merge_edges["rows"],
        json!([
            {"parent_number": 1, "parent_hash": main_c},
            {"parent_number": 2, "parent_hash": side}
        ])
    );

    // Range A..B includes edges whose parent falls outside the range.
    let ranged = query(
        r,
        &[
            "--rev",
            &format!("{root}..{side}"),
            "select commit_hash, parent_number, parent_hash from parents",
        ],
    );
    assert_eq!(
        ranged["rows"],
        json!([{"commit_hash": side, "parent_number": 1, "parent_hash": root}])
    );

    // Projection without commit_hash still counts accurately.
    assert_eq!(
        query(r, &["select count(*) as n from parents"])["rows"][0]["n"],
        4
    );
}

#[test]
fn tags_distinguish_annotated_lightweight_and_nested() {
    let tmp = repo();
    let r = tmp.path();
    assert_eq!(query(r, &["select * from tags"])["rows"], json!([]));
    std::fs::write(r.join("a"), "hello\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "commit message"]);
    let head = git(r, &["rev-parse", "HEAD"]);
    let blob = git(r, &["rev-parse", "HEAD:a"]);
    git(r, &["tag", "light"]);
    git(r, &["tag", "-a", "v1", "-m", "release 1\n\nnotes"]);
    let v1_hash = git(r, &["rev-parse", "refs/tags/v1"]);
    git(r, &["tag", "-a", "nested", "v1", "-m", "outer"]);
    git(r, &["tag", "-a", "blobtag", "HEAD:a", "-m", "file tag"]);

    let rows = query(r, &["select * from tags order by tag_name"]);
    let rows = rows["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4);

    // blobtag
    assert_eq!(rows[0]["tag_name"], "blobtag");
    assert_eq!(rows[0]["target_hash"], blob);
    assert_eq!(rows[0]["target_type"], "blob");
    assert_eq!(rows[0]["tagger_name"], "Bob");
    assert_eq!(rows[0]["tagger_email"], "bob@example.org");
    assert_eq!(rows[0]["tagged_at"], "2021-01-01T04:00:01Z");
    assert_eq!(rows[0]["message"], "file tag\n");

    // lightweight tag has NULL annotation metadata (does not leak commit message)
    assert_eq!(rows[1]["tag_name"], "light");
    assert!(rows[1]["tag_hash"].is_null());
    assert_eq!(rows[1]["target_hash"], head);
    assert_eq!(rows[1]["target_type"], "commit");
    assert!(rows[1]["tagger_name"].is_null());
    assert!(rows[1]["tagger_email"].is_null());
    assert!(rows[1]["tagged_at"].is_null());
    assert!(rows[1]["message"].is_null());

    // nested annotated tag peels to commit
    assert_eq!(rows[2]["tag_name"], "nested");
    assert_eq!(rows[2]["target_hash"], head);
    assert_eq!(rows[2]["target_type"], "commit");
    assert_eq!(rows[2]["message"], "outer\n");

    // v1 annotated tag preserves multiline message
    assert_eq!(rows[3]["tag_name"], "v1");
    assert_eq!(rows[3]["tag_hash"], v1_hash);
    assert_eq!(rows[3]["target_hash"], head);
    assert_eq!(rows[3]["message"], "release 1\n\nnotes\n");

    // Narrow projections work without touching message/tagger fields.
    assert_eq!(
        query(r, &["select tag_name from tags order by tag_name"])["rows"],
        json!([
            {"tag_name": "blobtag"},
            {"tag_name": "light"},
            {"tag_name": "nested"},
            {"tag_name": "v1"}
        ])
    );
    assert_eq!(
        query(
            r,
            &["select tag_name, target_type from tags order by tag_name"]
        )["rows"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

#[test]
fn diff_captures_net_changes_including_merges_and_projections() {
    let tmp = repo();
    let r = tmp.path();
    std::fs::write(r.join("keep"), "a\n").unwrap();
    std::fs::write(r.join("drop"), "bye\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "base"]);
    git(r, &["tag", "v1"]);

    git(r, &["checkout", "-b", "side"]);
    std::fs::write(r.join("keep"), "a\nb\n").unwrap();
    git(r, &["add", "keep"]);
    git(r, &["commit", "-m", "edit keep"]);

    git(r, &["checkout", "main"]);
    git(r, &["merge", "--no-ff", "--no-commit", "side"]);
    git(r, &["rm", "drop"]);
    std::fs::write(r.join("merge-added"), "hi\n").unwrap();
    git(r, &["add", "merge-added"]);
    git(r, &["commit", "-m", "merge"]);

    let rows = query(
        r,
        &["select path, status, additions, deletions from diff('v1', 'HEAD') order by path"],
    );
    assert_eq!(
        rows["rows"],
        json!([
            {"path": "drop", "status": "D", "additions": 0, "deletions": 1},
            {"path": "keep", "status": "M", "additions": 1, "deletions": 0},
            {"path": "merge-added", "status": "A", "additions": 1, "deletions": 0}
        ])
    );
    // Name-only and identical-tree diffs
    assert_eq!(
        query(r, &["select path from diff('v1', 'HEAD') order by path"])["rows"],
        json!([{"path": "drop"}, {"path": "keep"}, {"path": "merge-added"}])
    );
    assert_eq!(
        query(r, &["select * from diff('v1', 'v1')"])["rows"],
        json!([])
    );
    let bad = run(r, &["select * from diff('missing', 'HEAD')"]);
    assert!(!bad.status.success());
}

#[test]
fn blame_and_read_file_work_from_subdir_and_bare_repo() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();
    // Unborn HEAD returns 0 rows cleanly.
    assert_eq!(
        query(r, &["select * from blame('a.txt')"])["rows"],
        json!([])
    );
    assert_eq!(
        query(r, &["select * from read_file('a.txt')"])["rows"],
        json!([])
    );

    fs::create_dir(r.join("sub")).unwrap();
    fs::write(r.join("a.txt"), "first\nsecond\n").unwrap();
    fs::write(r.join("bin.dat"), [0u8, 255, 1]).unwrap();
    fs::write(r.join("empty.txt"), "").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "c1"]);
    let c1 = git(r, &["rev-parse", "HEAD"]);

    fs::write(r.join("a.txt"), "first\nchanged\n").unwrap();
    git(r, &["add", "a.txt"]);
    git(r, &["commit", "-m", "c2"]);
    let c2 = git(r, &["rev-parse", "HEAD"]);

    // Blame from a subdirectory resolves repo-relative path and joins to commits.
    let blamed = query(
        &r.join("sub"),
        &[
            "select b.line_no, b.commit_hash, b.original_line_no, b.original_path, b.line, c.subject \
             from blame('a.txt') b join commits c using (commit_hash) order by b.line_no",
        ],
    );
    assert_eq!(
        blamed["rows"],
        json!([
            {"line_no": 1, "commit_hash": c1, "original_line_no": 1, "original_path": "a.txt", "line": "first", "subject": "c1"},
            {"line_no": 2, "commit_hash": c2, "original_line_no": 2, "original_path": "a.txt", "line": "changed", "subject": "c2"}
        ])
    );

    // Historical rev named parameter on blame and read_file, plus empty file blame.
    let hist = query(
        r,
        &["select line_no, line from blame('a.txt', rev := 'HEAD~1') order by line_no"],
    );
    assert_eq!(
        hist["rows"],
        json!([{"line_no": 1, "line": "first"}, {"line_no": 2, "line": "second"}])
    );
    assert_eq!(
        query(r, &["select * from blame('empty.txt')"])["rows"],
        json!([])
    );

    // read_file from bare repo and subdir
    let bare = tempfile::tempdir().unwrap();
    git(
        r,
        &["clone", "--bare", "-q", ".", bare.path().to_str().unwrap()],
    );
    let file = query(
        bare.path(),
        &["select path, size, content from read_file('a.txt', rev := 'HEAD~1')"],
    );
    assert_eq!(
        file["rows"],
        json!([{"path": "a.txt", "size": 13, "content": "first\nsecond\n"}])
    );
    assert_eq!(
        query(bare.path(), &["select count(*) as n from blame('a.txt')"])["rows"][0]["n"],
        2
    );

    // Metadata-only projection on binary file works; requesting content rejects invalid UTF-8.
    let meta = query(r, &["select path, size from read_file('bin.dat')"]);
    assert_eq!(meta["rows"], json!([{"path": "bin.dat", "size": 3}]));
    assert!(
        !run(r, &["select content from read_file('bin.dat')"])
            .status
            .success()
    );

    // max_bytes cap rejects oversized reads and missing/directory paths fail cleanly.
    assert!(
        !run(r, &["select * from read_file('a.txt', max_bytes := 5)"])
            .status
            .success()
    );
    assert!(
        !run(r, &["select * from read_file('missing')"])
            .status
            .success()
    );
    assert!(!run(r, &["select * from read_file('sub')"]).status.success());
    assert!(!run(r, &["select * from blame('missing')"]).status.success());
    assert!(
        !run(r, &["select * from diff(NULL, 'HEAD')"])
            .status
            .success()
    );
    assert!(!run(r, &["select * from blame(NULL)"]).status.success());
    assert!(!run(r, &["select * from read_file(NULL)"]).status.success());
    assert_eq!(
        query(
            r,
            &["select count(*) as n from blame('a.txt', rev := NULL)"]
        )["rows"][0]["n"],
        2
    );
    assert_eq!(
        query(
            r,
            &["select size from read_file('a.txt', rev := NULL, max_bytes := NULL)"]
        )["rows"][0]["size"],
        14
    );
}

#[test]
fn cli_file_stdin_and_compact_formats() {
    use std::{io::Write, process::Stdio};
    let tmp = repo();
    let r = tmp.path();
    git(
        r,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "line1\n\nline2\twith\\slash",
        ],
    );

    // -f FILE with --jsonl
    let qpath = tmp.path().join("q.sql");
    std::fs::write(
        &qpath,
        "select subject, message, null as empty from commits",
    )
    .unwrap();
    let out = run(r, &["--jsonl", "-f", qpath.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let lines: Vec<_> = std::str::from_utf8(&out.stdout).unwrap().lines().collect();
    assert_eq!(lines.len(), 1);
    let row: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!(row["subject"], "line1");
    assert_eq!(row["empty"], Value::Null);

    // Positional "-" reads SQL from stdin with --tsv (escapes tabs, newlines, backslashes)
    let mut child = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .args(["--repo", r.to_str().unwrap(), "--tsv", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"select subject, message, null as empty from commits")
        .unwrap();
    let tsv = child.wait_with_output().unwrap();
    assert!(
        tsv.status.success(),
        "{}",
        String::from_utf8_lossy(&tsv.stderr)
    );
    let tsv_str = std::str::from_utf8(&tsv.stdout).unwrap();
    assert_eq!(
        tsv_str,
        "subject\tmessage\tempty\nline1\tline1\\n\\nline2\\twith\\\\slash\\n\t\n"
    );

    // --csv quotes commas, quotes and newlines per RFC 4180
    let csv = run(
        r,
        &[
            "--csv",
            "select 'a, \"b\"' as quoted, message, null as empty from commits",
        ],
    );
    assert!(
        csv.status.success(),
        "{}",
        String::from_utf8_lossy(&csv.stderr)
    );
    assert_eq!(
        std::str::from_utf8(&csv.stdout).unwrap(),
        "quoted,message,empty\n\"a, \"\"b\"\"\",\"line1\n\nline2\twith\\slash\n\",\n"
    );

    // Schema discovery supports --json, --jsonl, --tsv, --csv
    let schema = query(r, &["schema"]);
    assert_eq!(schema["tables"].as_array().unwrap().len(), 10);
    assert_eq!(schema["table_functions"].as_array().unwrap().len(), 8);
    assert!(run(r, &["--jsonl", "schema"]).status.success());
    assert!(run(r, &["--tsv", "schema"]).status.success());
    assert!(run(r, &["--csv", "schema"]).status.success());

    // Conflicting format flags fail cleanly
    assert!(!run(r, &["--json", "--tsv", "select 1"]).status.success());
    assert!(!run(r, &["--csv", "--jsonl", "select 1"]).status.success());
}

#[test]
fn blame_porcelain_renames_no_trailing_lf_and_read_file_limits() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();
    let odd = "quoted \"name\"\tfile.txt";
    fs::write(r.join("orig.txt"), "top\nmiddle\nbottom").unwrap();
    fs::write(r.join("empty.txt"), "").unwrap();
    fs::write(r.join(odd), "odd line").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "c1"]);
    let c1 = git(r, &["rev-parse", "HEAD"]);
    let link_blob = git(r, &["rev-parse", "HEAD:orig.txt"]);

    // Rename orig.txt -> moved.txt and edit only the middle line so c1 owns
    // two non-contiguous blocks (line 1 and line 3, no trailing LF).
    git(r, &["mv", "orig.txt", "moved.txt"]);
    fs::write(r.join("moved.txt"), "top\npatched\nbottom").unwrap();
    git(
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{link_blob},sym"),
        ],
    );
    git(
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{c1},submod"),
        ],
    );
    git(r, &["add", "moved.txt"]);
    git(r, &["commit", "-m", "c2"]);
    let c2 = git(r, &["rev-parse", "HEAD"]);

    let blamed = query(r, &["select * from blame('moved.txt') order by line_no"]);
    assert_eq!(
        blamed["rows"],
        json!([
            {"line_no": 1, "commit_hash": c1, "original_line_no": 1, "original_path": "orig.txt", "line": "top"},
            {"line_no": 2, "commit_hash": c2, "original_line_no": 2, "original_path": "moved.txt", "line": "patched"},
            {"line_no": 3, "commit_hash": c1, "original_line_no": 3, "original_path": "orig.txt", "line": "bottom"}
        ])
    );
    // Omitting original_path skips filename caching without breaking alignment.
    assert_eq!(
        query(
            r,
            &["select line_no, line from blame('moved.txt') order by line_no"]
        )["rows"],
        json!([
            {"line_no": 1, "line": "top"},
            {"line_no": 2, "line": "patched"},
            {"line_no": 3, "line": "bottom"}
        ])
    );
    // Quoted/tab filename unquotes cleanly end-to-end.
    assert_eq!(
        query(
            r,
            &["select original_path, line from blame('quoted \"name\"\tfile.txt')"]
        )["rows"],
        json!([{"original_path": odd, "line": "odd line"}])
    );

    // read_file: empty file, symlink blob (read as text, not followed), gitlink rejected, max_bytes bounds.
    assert_eq!(
        query(
            r,
            &["select path, size, content from read_file('empty.txt')"]
        )["rows"],
        json!([{"path": "empty.txt", "size": 0, "content": ""}])
    );
    assert_eq!(
        query(r, &["select path, content from read_file('sym')"])["rows"],
        json!([{"path": "sym", "content": "top\nmiddle\nbottom"}])
    );
    let gitlink = run(r, &["--json", "select * from read_file('submod')"]);
    assert!(!gitlink.status.success());
    assert!(String::from_utf8_lossy(&gitlink.stderr).contains("not a blob"));
    assert!(
        !run(
            r,
            &["select * from read_file('empty.txt', max_bytes := -1)"]
        )
        .status
        .success()
    );
    assert!(
        !run(
            r,
            &["select * from read_file('empty.txt', max_bytes := 20000000)"]
        )
        .status
        .success()
    );
}

#[test]
fn changes_and_diff_handle_type_changes_gitlinks_colons_and_hostile_config() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();
    fs::write(r.join("item"), "a\nb\n").unwrap();
    fs::write(r.join(":colon"), "one\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "init"]);
    let c1 = git(r, &["rev-parse", "HEAD"]);

    // Hostile repository-local Git config should not perturb scans.
    for (k, v) in [
        ("log.mailmap", "true"),
        ("log.showRoot", "false"),
        ("diff.renames", "copies"),
        ("diff.submodule", "diff"),
        ("diff.noprefix", "true"),
        ("core.quotePath", "true"),
    ] {
        git(r, &["config", k, v]);
    }
    fs::write(
        r.join(".mailmap"),
        "Mapped <mapped@example.org> <ada@example.org>\n",
    )
    .unwrap();
    fs::write(r.join("item_copy"), "a\nb\n").unwrap();
    fs::write(r.join(":colon"), "two\n").unwrap();
    let target_blob = git(r, &["rev-parse", "HEAD::colon"]);
    git(r, &["rm", "--cached", "item"]);
    git(
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("120000,{target_blob},item"),
        ],
    );
    git(
        r,
        &[
            "update-index",
            "--add",
            "--cacheinfo",
            &format!("160000,{c1},submod"),
        ],
    );
    git(
        r,
        &[
            "--literal-pathspecs",
            "add",
            "--",
            ".mailmap",
            "item_copy",
            ":colon",
        ],
    );
    git(r, &["commit", "-m", "second"]);

    // Mailmap must not rewrite raw identities.
    assert_eq!(
        query(r, &["select distinct author_email from commits"])["rows"],
        json!([{"author_email": "ada@example.org"}])
    );

    // Root commit still included despite log.showRoot=false; status T, gitlink, and :colon parse cleanly.
    let diff_rows = query(
        r,
        &[&format!(
            "select path, status, old_mode, new_mode, additions, deletions from diff('{c1}', 'HEAD') order by path"
        )],
    );
    assert_eq!(
        diff_rows["rows"],
        json!([
            {"path": ".mailmap", "status": "A", "old_mode": null, "new_mode": "100644", "additions": 1, "deletions": 0},
            {"path": ":colon", "status": "M", "old_mode": "100644", "new_mode": "100644", "additions": 1, "deletions": 1},
            {"path": "item", "status": "T", "old_mode": "100644", "new_mode": "120000", "additions": 1, "deletions": 2},
            {"path": "item_copy", "status": "A", "old_mode": null, "new_mode": "100644", "additions": 2, "deletions": 0},
            {"path": "submod", "status": "A", "old_mode": null, "new_mode": "160000", "additions": 1, "deletions": 0}
        ])
    );
    assert_eq!(
        query(r, &["select count(*) as n from changes"])["rows"][0]["n"],
        7
    );
    assert_eq!(
        query(r, &["select count(*) as n from changes where status = 'T'"])["rows"][0]["n"],
        1
    );
}

#[test]
fn errors_formatting_file_stdin_and_special_types() {
    use std::{io::Write, process::Stdio};
    let tmp = repo();
    let r = tmp.path();
    git(r, &["commit", "--allow-empty", "-m", "ok"]);

    // --repo pointing to a regular file fails clearly.
    let file_path = tmp.path().join("not_a_dir");
    std::fs::write(&file_path, "hi").unwrap();
    let bad_repo = run(&file_path, &["--json", "select 1"]);
    assert!(!bad_repo.status.success());
    let err: Value = serde_json::from_slice(&bad_repo.stderr).unwrap();
    assert!(err["error"].as_str().unwrap().contains("not a directory"));

    // DuckDB binder error is cleaned of internal query(?) wrapper and error code suffix.
    let bad_sql = run(r, &["--json", "select bogus from commits"]);
    assert!(!bad_sql.status.success());
    assert!(bad_sql.stdout.is_empty());
    let err: Value = serde_json::from_slice(&bad_sql.stderr).unwrap();
    let msg = err["error"].as_str().unwrap();
    assert!(!msg.contains("SELECT * FROM query(?)"));
    assert!(!msg.contains("Unknown error code"));

    // Non-UTF-8 commit message fails cleanly with valid JSON error on stderr.
    let mut fi = Command::new("git")
        .current_dir(r)
        .args(["fast-import", "--quiet"])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    fi.stdin
        .take()
        .unwrap()
        .write_all(b"commit refs/heads/badutf8\ncommitter Ada <ada@example.org> 1600000000 +0000\ndata 5\nbad\xff!\n")
        .unwrap();
    assert!(fi.wait().unwrap().success());
    let bad_utf8 = run(
        r,
        &["--rev", "badutf8", "--json", "select subject from commits"],
    );
    assert!(!bad_utf8.status.success());
    assert!(bad_utf8.stdout.is_empty());
    let err: Value = serde_json::from_slice(&bad_utf8.stderr).unwrap();
    assert!(err["error"].as_str().unwrap().contains("invalid UTF-8"));

    // -f - reads SQL from stdin.
    let mut child = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .args(["--repo", r.to_str().unwrap(), "--tsv", "-f", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"select 42 as answer")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    assert_eq!(std::str::from_utf8(&out.stdout).unwrap(), "answer\n42\n");

    // Special Arrow types across --json, --jsonl, --tsv, --csv.
    let types_sql = "select 'NaN'::DOUBLE as nan_v, 'Inf'::DOUBLE as inf_v, 1.25 as dec_v, \
                     1000000000000000000000000000::HUGEINT as huge_v, to_timestamp(0) as ts_v";
    let j = query(r, &[types_sql]);
    assert_eq!(
        j["rows"],
        json!([{
            "nan_v": "NaN",
            "inf_v": "inf",
            "dec_v": "1.25",
            "huge_v": "1000000000000000000000000000",
            "ts_v": "1970-01-01T00:00:00Z"
        }])
    );
    for flag in ["--jsonl", "--tsv", "--csv"] {
        let res = run(r, &[flag, types_sql]);
        assert!(
            res.status.success(),
            "{flag}: {}",
            String::from_utf8_lossy(&res.stderr)
        );
        assert!(
            std::str::from_utf8(&res.stdout)
                .unwrap()
                .contains("1970-01-01T00:00:00Z")
        );
    }
}

#[test]
fn bundled_json_extension_works_and_blocks_file_reads() {
    let tmp = repo();
    let r = tmp.path();
    std::fs::write(
        r.join("package.json"),
        r#"{"name":"demo","version":"1.2.3","deps":["a","b"]}"#,
    )
    .unwrap();
    git(r, &["add", "package.json"]);
    git(r, &["commit", "-m", "v1"]);

    std::fs::write(
        r.join("package.json"),
        r#"{"name":"demo","version":"2.0.0","deps":["a","b","c"]}"#,
    )
    .unwrap();
    git(r, &["add", "package.json"]);
    git(r, &["commit", "-m", "v2"]);

    let current_sql = "select json_extract_string(content, '$.name') as name, \
                       content->>'$.version' as version, \
                       json_array_length(content, '$.deps') as dep_count, \
                       json_valid(content) as valid \
                       from read_file('package.json')";
    let current = query(r, &[current_sql]);
    assert_eq!(
        current["rows"],
        json!([{
            "name": "demo",
            "version": "2.0.0",
            "dep_count": 3,
            "valid": true
        }])
    );

    let prev_sql = "select content->>'$.version' as version, \
                    json_extract(content, '$.name') as raw_name \
                    from read_file('package.json', 'HEAD~1')";
    let prev = query(r, &[prev_sql]);
    assert_eq!(
        prev["rows"],
        json!([{"version": "1.2.3", "raw_name": "\"demo\""}])
    );

    let version_sql = "select json_extract_string(content, '$.version') as v \
                       from read_file('package.json')";
    for flag in ["--tsv", "--csv", "--jsonl"] {
        let out = run(r, &[flag, version_sql]);
        assert!(
            out.status.success(),
            "{flag}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(std::str::from_utf8(&out.stdout).unwrap().contains("2.0.0"));
    }

    // Bundling json must not allow reading local files directly; external access stays disabled.
    let path = r.join("package.json");
    for fn_name in ["read_json", "read_json_auto"] {
        let sql = format!("select * from {fn_name}('{}')", path.display());
        let blocked = run(r, &["--json", &sql]);
        assert!(!blocked.status.success(), "{fn_name} should be blocked");
        assert!(blocked.stdout.is_empty());
        let err: Value = serde_json::from_slice(&blocked.stderr).unwrap();
        let msg = err["error"].as_str().unwrap().to_lowercase();
        assert!(
            msg.contains("disabled by configuration"),
            "unexpected error for {fn_name}: {err}"
        );
    }
}

#[test]
fn expanded_output_and_version_command() {
    // askgit version works outside any git repository.
    let non_repo = tempfile::tempdir().unwrap();
    let v_plain = run(non_repo.path(), &["version"]);
    assert!(v_plain.status.success());
    assert_eq!(
        std::str::from_utf8(&v_plain.stdout).unwrap(),
        format!("askgit {}\n", env!("CARGO_PKG_VERSION"))
    );
    let v_json = query(non_repo.path(), &["version"]);
    assert_eq!(v_json, json!({"version": env!("CARGO_PKG_VERSION")}));

    // -x / --expanded renders vertical records with multiline values and NULLs.
    let tmp = repo();
    let r = tmp.path();
    git(r, &["commit", "--allow-empty", "-m", "first\n\nbody line"]);
    let id = git(r, &["rev-parse", "HEAD"]);
    let out = run(
        r,
        &[
            "-x",
            "select commit_hash, subject, message, null as extra from commits",
        ],
    );
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = std::str::from_utf8(&out.stdout).unwrap();
    assert!(text.contains("─[ RECORD 1 ]"));
    assert!(text.contains(&format!("commit_hash │ {id}")));
    assert!(text.contains("subject     │ first"));
    assert!(text.contains("message     │ first\n            │ \n            │ body line"));
    assert!(text.contains("extra       │ NULL"));

    // Empty result in expanded mode prints (0 rows).
    let empty = run(r, &["--expanded", "select 1 as n where false"]);
    assert!(empty.status.success());
    assert_eq!(std::str::from_utf8(&empty.stdout).unwrap(), "(0 rows)\n");
}

#[test]
fn schema_filter_timeout_and_repl() {
    use std::{io::Write, process::Stdio};
    let tmp = repo();
    let r = tmp.path();
    git(r, &["commit", "--allow-empty", "-m", "hello"]);

    // askgit schema <name> filters to a single table or table function.
    let single = query(r, &["schema", "commits"]);
    assert_eq!(single["tables"].as_array().unwrap().len(), 1);
    assert_eq!(single["tables"][0]["name"], "commits");
    assert!(single["table_functions"].as_array().unwrap().is_empty());

    let func = query(r, &["schema", "diff()"]);
    assert!(func["tables"].as_array().unwrap().is_empty());
    assert_eq!(func["table_functions"].as_array().unwrap().len(), 1);
    assert_eq!(func["table_functions"][0]["name"], "diff");

    let missing = run(r, &["--json", "schema", "nope"]);
    assert!(!missing.status.success());
    let err: Value = serde_json::from_slice(&missing.stderr).unwrap();
    assert!(err["error"].as_str().unwrap().contains("unknown table"));

    // --timeout rejects non-positive durations and interrupts slow queries.
    let bad_timeout = run(r, &["--timeout", "0", "select 1"]);
    assert!(!bad_timeout.status.success());

    let slow = run(
        r,
        &[
            "--timeout",
            "0.05",
            "--json",
            "select count(*) from range(5000000000)",
        ],
    );
    assert!(!slow.status.success());
    let err: Value = serde_json::from_slice(&slow.stderr).unwrap();
    assert!(err["error"].as_str().unwrap().contains("timed out"));

    // askgit repl runs multi-line SQL and dot commands cleanly.
    let mut child = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .args(["--repo", r.to_str().unwrap(), "repl"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(
            b".format jsonl\nSELECT subject\nFROM commits;\n.expanded\n.schema parents\n.quit\n",
        )
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = std::str::from_utf8(&out.stdout).unwrap();
    assert!(stdout.contains("Output format set to jsonl."));
    assert!(stdout.contains(r#"{"subject":"hello"}"#));
    assert!(stdout.contains("Expanded display is on."));
    assert!(stdout.contains("parent_number"));
}

#[test]
fn grep_and_search_diffs_cover_revs_flags_and_edge_cases() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();

    // Unborn HEAD returns 0 rows cleanly for both table functions.
    assert_eq!(
        query(r, &["select * from grep('hello')"])["rows"],
        json!([])
    );
    assert_eq!(
        query(r, &["select * from search_diffs('hello')"])["rows"],
        json!([])
    );

    fs::create_dir(r.join("src")).unwrap();
    fs::write(r.join("src/a.rs"), "fn alpha() {}\n// TODO: old\n").unwrap();
    fs::write(r.join("notes.txt"), "flag --timeout works\n").unwrap();
    fs::write(r.join("bin.dat"), b"binary\0alpha\0data").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "c1"]);
    let c1 = git(r, &["rev-parse", "HEAD"]);

    fs::write(r.join("src/a.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
    fs::write(r.join("src/b.rs"), "// todo: new\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "c2"]);
    let c2 = git(r, &["rev-parse", "HEAD"]);

    // grep skips binary files, supports ignore_case, pathspec, fixed, leading "-", and rev.
    let todos_sql = "select path, line_no, line \
                     from grep('TODO', pathspec := 'src/', ignore_case := true) \
                     order by path, line_no";
    let todos = query(r, &[todos_sql]);
    assert_eq!(
        todos["rows"],
        json!([{"path": "src/b.rs", "line_no": 1, "line": "// todo: new"}])
    );

    let old_todos = query(
        r,
        &["select path, line_no, line from grep('TODO', rev := 'HEAD~1')"],
    );
    assert_eq!(
        old_todos["rows"],
        json!([{"path": "src/a.rs", "line_no": 2, "line": "// TODO: old"}])
    );

    // Leading "-" pattern with fixed := true and binary skip check.
    let dash = query(
        r,
        &["select path, line_no from grep('--timeout', fixed := true)"],
    );
    assert_eq!(dash["rows"], json!([{"path": "notes.txt", "line_no": 1}]));

    let alpha = query(r, &["select path from grep('alpha') order by path"]);
    assert_eq!(alpha["rows"], json!([{"path": "src/a.rs"}]));

    // Zero matches returns 0 rows (not an error); invalid regex returns an error.
    assert_eq!(
        query(r, &["select * from grep('no_such_token_xyz')"])["rows"],
        json!([])
    );
    assert!(
        !run(r, &["select * from grep('[unclosed')"])
            .status
            .success()
    );

    // Subdirectory execution still returns repo-root-relative paths.
    let sub_hits = query(&r.join("src"), &["select path from grep('flag')"]);
    assert_eq!(sub_hits["rows"], json!([{"path": "notes.txt"}]));

    // Hostile grep.* Git config must not corrupt grep() output.
    for (k, v) in [
        ("grep.column", "true"),
        ("grep.heading", "true"),
        ("grep.break", "true"),
        ("grep.patternType", "fixed"),
    ] {
        git(r, &["config", k, v]);
    }
    let hostile = query(
        r,
        &["select path, line_no, line from grep('alpha|beta') order by path, line_no"],
    );
    assert_eq!(
        hostile["rows"],
        json!([
            {"path": "src/a.rs", "line_no": 1, "line": "fn alpha() {}"},
            {"path": "src/a.rs", "line_no": 2, "line": "fn beta() {}"}
        ])
    );

    // search_diffs(-S) finds c1 (added TODO) and c2 (removed TODO from a.rs).
    let pickaxe_sql = "select commit_hash, path, status, additions, deletions \
                       from search_diffs('TODO') order by status, path";
    let pickaxe = query(r, &[pickaxe_sql]);
    assert_eq!(
        pickaxe["rows"],
        json!([
            {"commit_hash": c1, "path": "src/a.rs", "status": "A", "additions": 2, "deletions": 0},
            {"commit_hash": c2, "path": "src/a.rs", "status": "M", "additions": 1, "deletions": 1}
        ])
    );

    // search_diffs with regex := true (-G) and ignore_case := true finds both c1 and c2 across paths.
    let regex_sql = "select s.commit_hash, c.subject, s.path \
                     from search_diffs('todo|beta', regex := true, ignore_case := true) s \
                     join commits c using (commit_hash) \
                     order by c.subject, s.path";
    let regex_hits = query(r, &[regex_sql]);
    assert_eq!(
        regex_hits["rows"],
        json!([
            {"commit_hash": c1, "subject": "c1", "path": "src/a.rs"},
            {"commit_hash": c2, "subject": "c2", "path": "src/a.rs"},
            {"commit_hash": c2, "subject": "c2", "path": "src/b.rs"}
        ])
    );
}

#[test]
fn opt_in_renames_and_mailmap_flags() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();

    fs::write(
        r.join(".mailmap"),
        "Ada Lovelace <ada@canonical.org> <ada@example.org>\n",
    )
    .unwrap();
    fs::write(r.join("orig.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "init"]);

    git(r, &["mv", "orig.txt", "moved.txt"]);
    fs::write(r.join("moved.txt"), "one\ntwo\nthree\nfour\nfive\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "rename"]);

    // Default identities are raw; --mailmap canonicalizes via .mailmap.
    assert_eq!(
        query(
            r,
            &["select distinct author_name, author_email from commits"]
        )["rows"],
        json!([{"author_name": "Ada", "author_email": "ada@example.org"}])
    );
    assert_eq!(
        query(
            r,
            &[
                "--mailmap",
                "select distinct author_name, author_email from commits",
            ],
        )["rows"],
        json!([{"author_name": "Ada Lovelace", "author_email": "ada@canonical.org"}])
    );

    // Default diff splits move into D + A; renames := true emits R with old_path and line counts.
    let split = query(
        r,
        &["select status, path, old_path from diff('HEAD~1', 'HEAD') order by status"],
    );
    assert_eq!(
        split["rows"],
        json!([
            {"status": "A", "path": "moved.txt", "old_path": null},
            {"status": "D", "path": "orig.txt", "old_path": null}
        ])
    );

    let renamed_sql = "select status, old_path, path, additions, deletions \
                       from diff('HEAD~1', 'HEAD', renames := true)";
    let renamed = query(r, &[renamed_sql]);
    assert_eq!(
        renamed["rows"],
        json!([{
            "status": "R",
            "old_path": "orig.txt",
            "path": "moved.txt",
            "additions": 1,
            "deletions": 0
        }])
    );

    // Numstat-only projection with renames := true also parses rename paths cleanly.
    let stats_only = query(
        r,
        &["select path, additions, deletions from diff('HEAD~1', 'HEAD', renames := true)"],
    );
    assert_eq!(
        stats_only["rows"],
        json!([{"path": "moved.txt", "additions": 1, "deletions": 0}])
    );

    // --renames flag enables rename detection for changes as well.
    let changes_renamed = query(
        r,
        &[
            "--renames",
            "select status, old_path, path, additions, deletions from changes where status = 'R'",
        ],
    );
    assert_eq!(
        changes_renamed["rows"],
        json!([{
            "status": "R",
            "old_path": "orig.txt",
            "path": "moved.txt",
            "additions": 1,
            "deletions": 0
        }])
    );
}

#[test]
fn status_view_and_all_refs_flag() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();

    fs::create_dir(r.join("sub")).unwrap();
    fs::write(r.join("keep.txt"), "base\n").unwrap();
    fs::write(r.join("orig.txt"), "move me\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "main1"]);

    // Create an unmerged side branch to verify --all.
    git(r, &["checkout", "-q", "-b", "side"]);
    fs::write(r.join("side.txt"), "side\n").unwrap();
    git(r, &["add", "side.txt"]);
    git(r, &["commit", "-m", "side1"]);
    git(r, &["checkout", "-q", "main"]);

    assert_eq!(
        query(r, &["select count(*) as n from commits"])["rows"][0]["n"],
        1
    );
    assert_eq!(
        query(r, &["--all", "select count(*) as n from commits"])["rows"][0]["n"],
        2
    );
    assert!(
        !run(r, &["--all", "--rev", "HEAD", "select 1"])
            .status
            .success()
    );

    // Dirty the working tree and index in several ways.
    fs::write(r.join("keep.txt"), "changed\n").unwrap();
    git(r, &["mv", "orig.txt", "renamed.txt"]);
    fs::write(r.join("staged.txt"), "new\n").unwrap();
    git(r, &["add", "staged.txt"]);
    fs::write(r.join("sub/untracked.txt"), "hi\n").unwrap();

    let status_sql = "select path, index_status, worktree_status, staged, old_path \
                      from status order by path";
    let st = query(r, &[status_sql]);
    assert_eq!(
        st["rows"],
        json!([
            {"path": "keep.txt", "index_status": null, "worktree_status": "M", "staged": false, "old_path": null},
            {"path": "renamed.txt", "index_status": "R", "worktree_status": null, "staged": true, "old_path": "orig.txt"},
            {"path": "staged.txt", "index_status": "A", "worktree_status": null, "staged": true, "old_path": null},
            {"path": "sub/untracked.txt", "index_status": null, "worktree_status": "?", "staged": false, "old_path": null}
        ])
    );

    // Running from a subdirectory still emits repo-root-relative paths.
    let sub_st = query(
        &r.join("sub"),
        &["select path from status where staged order by path"],
    );
    assert_eq!(
        sub_st["rows"],
        json!([{"path": "renamed.txt"}, {"path": "staged.txt"}])
    );

    // Bare repositories reject status clearly.
    let bare = tempfile::tempdir().unwrap();
    git(
        r,
        &["clone", "--bare", "-q", ".", bare.path().to_str().unwrap()],
    );
    let bare_err = run(bare.path(), &["--json", "select * from status"]);
    assert!(!bare_err.status.success());
    let err: Value = serde_json::from_slice(&bare_err.stderr).unwrap();
    assert!(err["error"].as_str().unwrap().contains("working tree"));
}

#[test]
fn diff_hunks_tracks_line_numbers_filters_and_edge_cases() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();

    fs::create_dir(r.join("sub")).unwrap();
    fs::write(r.join("edit.txt"), "one\ntwo\nthree\n").unwrap();
    fs::write(r.join("remove.txt"), "gone1\ngone2\n").unwrap();
    fs::write(r.join("has space.txt"), "before\n").unwrap();
    fs::write(r.join("bin.dat"), [0u8, 1, 2, 255]).unwrap();
    fs::write(r.join("orig.txt"), "line1\nline2\nline3\nline4\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "base"]);

    // Hostile diff prefix config must not break hunk path parsing.
    git(r, &["config", "diff.noprefix", "true"]);
    git(r, &["config", "diff.mnemonicPrefix", "true"]);

    // Include literal diff-like lines in content to ensure hunk line counters prevent misparsing.
    fs::write(
        r.join("edit.txt"),
        "one\ntwo-edited\ndiff --git a/fake b/fake\n@@ -1 +1 @@\nthree\n",
    )
    .unwrap();
    git(r, &["rm", "-q", "remove.txt"]);
    fs::write(r.join("has space.txt"), "after\n").unwrap();
    fs::write(r.join("bin.dat"), [0u8, 9, 8, 255]).unwrap();
    git(r, &["mv", "orig.txt", "moved.txt"]);
    fs::write(r.join("moved.txt"), "line1\nline2\nline3\nline4\nline5\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "head"]);

    // Filter to edit.txt from a subdirectory to verify repo-root path resolution and exact line numbers.
    let edit_sql = "select path, old_line_no, new_line_no, kind, line \
                    from diff_hunks('HEAD~1', 'HEAD', path := 'edit.txt') \
                    order by coalesce(old_line_no, new_line_no), kind desc";
    let edit_rows = query(&r.join("sub"), &[edit_sql]);
    assert_eq!(
        edit_rows["rows"],
        json!([
            {"path": "edit.txt", "old_line_no": 2, "new_line_no": null, "kind": "-", "line": "two"},
            {"path": "edit.txt", "old_line_no": null, "new_line_no": 2, "kind": "+", "line": "two-edited"},
            {"path": "edit.txt", "old_line_no": null, "new_line_no": 3, "kind": "+", "line": "diff --git a/fake b/fake"},
            {"path": "edit.txt", "old_line_no": null, "new_line_no": 4, "kind": "+", "line": "@@ -1 +1 @@"}
        ])
    );

    // Deleted file uses old path and old_line_no; space path strips trailing tab; binary file is skipped.
    let del_sql = "select path, old_line_no, new_line_no, kind, line \
                   from diff_hunks('HEAD~1', 'HEAD', path := 'remove.txt') \
                   order by old_line_no";
    assert_eq!(
        query(r, &[del_sql])["rows"],
        json!([
            {"path": "remove.txt", "old_line_no": 1, "new_line_no": null, "kind": "-", "line": "gone1"},
            {"path": "remove.txt", "old_line_no": 2, "new_line_no": null, "kind": "-", "line": "gone2"}
        ])
    );

    let space_sql = "select path, kind, line \
                     from diff_hunks('HEAD~1', 'HEAD', path := 'has space.txt') \
                     order by kind";
    assert_eq!(
        query(r, &[space_sql])["rows"],
        json!([
            {"path": "has space.txt", "kind": "+", "line": "after"},
            {"path": "has space.txt", "kind": "-", "line": "before"}
        ])
    );

    assert_eq!(
        query(
            r,
            &["select count(*) as n from diff_hunks('HEAD~1', 'HEAD') where path = 'bin.dat'"]
        )["rows"][0]["n"],
        0
    );

    // renames := true tracks moved.txt with only the single added line instead of full D+A.
    let rename_sql = "select path, old_line_no, new_line_no, kind, hunk_header, line \
                      from diff_hunks('HEAD~1', 'HEAD', renames := true) \
                      where path = 'moved.txt'";
    let renamed = query(r, &[rename_sql]);
    let rows = renamed["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["path"], "moved.txt");
    assert!(rows[0]["old_line_no"].is_null());
    assert_eq!(rows[0]["new_line_no"], 5);
    assert_eq!(rows[0]["kind"], "+");
    let header = rows[0]["hunk_header"].as_str().unwrap();
    assert!(header.starts_with("@@ -4,0 +5 @@"));
    assert_eq!(rows[0]["line"], "line5");

    // Identical revisions return 0 rows; invalid revision errors cleanly.
    assert_eq!(
        query(r, &["select * from diff_hunks('HEAD', 'HEAD')"])["rows"],
        json!([])
    );
    assert!(
        !run(r, &["select * from diff_hunks('missing', 'HEAD')"])
            .status
            .success()
    );
}

#[test]
fn tree_branches_trailers_and_diff_worktree() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();

    // Unborn HEAD: tree() and trailers return 0 rows; staged diff_worktree still works.
    assert_eq!(query(r, &["select * from tree()"])["rows"], json!([]));
    assert_eq!(query(r, &["select * from trailers"])["rows"], json!([]));
    fs::write(r.join("init.txt"), "alpha\n").unwrap();
    git(r, &["add", "init.txt"]);
    let unborn_staged = query(
        r,
        &["select path, new_line_no, kind, line from diff_worktree(scope := 'staged')"],
    );
    assert_eq!(
        unborn_staged["rows"],
        json!([{"path": "init.txt", "new_line_no": 1, "kind": "+", "line": "alpha"}])
    );
    git(
        r,
        &[
            "commit",
            "-m",
            "initial\n\nCo-authored-by: Bob <bob@example.org>\nSigned-off-by: Ada <ada@example.org>",
        ],
    );
    let c1 = git(r, &["rev-parse", "HEAD"]);
    git(r, &["tag", "v1"]);

    // Second commit on a feature branch tracking main, plus a gone-upstream branch and remote ref.
    git(r, &["checkout", "-q", "-b", "old"]);
    git(r, &["checkout", "-q", "-b", "stale"]);
    git(r, &["branch", "--set-upstream-to=old", "stale"]);
    git(r, &["branch", "-D", "old"]);

    git(r, &["checkout", "-q", "-b", "feat", "main"]);
    git(r, &["branch", "--set-upstream-to=main", "feat"]);
    fs::write(r.join("init.txt"), "alpha\nbeta\n").unwrap();
    fs::write(r.join("extra.txt"), "only-on-feat\n").unwrap();
    git(r, &["add", "."]);
    git(r, &["commit", "-m", "feat commit"]);

    // Clone into a bare remote and fetch so refs/remotes/origin/HEAD exists and gets skipped.
    let remote = tempfile::tempdir().unwrap();
    git(
        r,
        &[
            "clone",
            "--bare",
            "-q",
            ".",
            remote.path().to_str().unwrap(),
        ],
    );
    git(
        r,
        &["remote", "add", "origin", remote.path().to_str().unwrap()],
    );
    git(r, &["fetch", "-q", "origin"]);
    git(r, &["remote", "set-head", "origin", "-a"]);

    // tree(rev) inspects historical trees without changing --rev.
    let v1_tree = query(r, &["select path from tree('v1') order by path"]);
    assert_eq!(v1_tree["rows"], json!([{"path": "init.txt"}]));
    let head_tree = query(r, &["select path from tree() order by path"]);
    assert_eq!(
        head_tree["rows"],
        json!([{"path": "extra.txt"}, {"path": "init.txt"}])
    );

    // branches reports local & remote branches, tracking state, and skips origin/HEAD symref.
    let branch_sql = "select name, is_remote, is_head, upstream, ahead, behind, track_status \
                      from branches where not is_remote order by name";
    assert_eq!(
        query(r, &[branch_sql])["rows"],
        json!([
            {"name": "feat", "is_remote": false, "is_head": true, "upstream": "main", "ahead": 1, "behind": 0, "track_status": "ahead"},
            {"name": "main", "is_remote": false, "is_head": false, "upstream": null, "ahead": null, "behind": null, "track_status": null},
            {"name": "stale", "is_remote": false, "is_head": false, "upstream": "old", "ahead": null, "behind": null, "track_status": "gone"}
        ])
    );
    let remote_sql = "select name from branches where is_remote order by name";
    assert_eq!(
        query(r, &[remote_sql])["rows"],
        json!([
            {"name": "origin/feat"},
            {"name": "origin/main"},
            {"name": "origin/stale"}
        ])
    );

    // trailers extracts ordered key/value pairs per commit.
    let trailers_sql = "select commit_hash, trailer_number, key, value \
                        from trailers order by commit_hash, trailer_number";
    assert_eq!(
        query(r, &[trailers_sql])["rows"],
        json!([
            {"commit_hash": c1, "trailer_number": 1, "key": "Co-authored-by", "value": "Bob <bob@example.org>"},
            {"commit_hash": c1, "trailer_number": 2, "key": "Signed-off-by", "value": "Ada <ada@example.org>"}
        ])
    );

    // diff_worktree supports staged, unstaged (default), and all scopes, and rejects bare repos.
    fs::write(r.join("init.txt"), "alpha\nbeta-staged\n").unwrap();
    git(r, &["add", "init.txt"]);
    fs::write(r.join("init.txt"), "alpha\nbeta-staged\ngamma-unstaged\n").unwrap();

    let staged_sql = "select path, old_line_no, new_line_no, kind, line \
                      from diff_worktree(scope := 'staged') \
                      order by coalesce(old_line_no, new_line_no), kind desc";
    assert_eq!(
        query(r, &[staged_sql])["rows"],
        json!([
            {"path": "init.txt", "old_line_no": 2, "new_line_no": null, "kind": "-", "line": "beta"},
            {"path": "init.txt", "old_line_no": null, "new_line_no": 2, "kind": "+", "line": "beta-staged"}
        ])
    );

    let unstaged_sql = "select path, new_line_no, kind, line from diff_worktree()";
    assert_eq!(
        query(r, &[unstaged_sql])["rows"],
        json!([{"path": "init.txt", "new_line_no": 3, "kind": "+", "line": "gamma-unstaged"}])
    );

    let all_sql = "select path, old_line_no, new_line_no, kind, line \
                   from diff_worktree(scope := 'all', path := 'init.txt') \
                   order by coalesce(old_line_no, new_line_no), kind desc";
    assert_eq!(
        query(r, &[all_sql])["rows"],
        json!([
            {"path": "init.txt", "old_line_no": 2, "new_line_no": null, "kind": "-", "line": "beta"},
            {"path": "init.txt", "old_line_no": null, "new_line_no": 2, "kind": "+", "line": "beta-staged"},
            {"path": "init.txt", "old_line_no": null, "new_line_no": 3, "kind": "+", "line": "gamma-unstaged"}
        ])
    );

    assert!(
        !run(r, &["select * from diff_worktree(scope := 'invalid')"])
            .status
            .success()
    );
    assert!(
        !run(remote.path(), &["select * from diff_worktree()"])
            .status
            .success()
    );
}

#[test]
fn history_filters_markdown_no_header_and_completions() {
    use std::fs;
    let tmp = repo();
    let r = tmp.path();

    fs::create_dir(r.join("src")).unwrap();
    fs::write(r.join("src/a.rs"), "a\n").unwrap();
    git(r, &["add", "."]);
    git_at(
        r,
        &["commit", "-m", "early"],
        "Ada",
        "ada@example.org",
        "2020-01-01T00:00:00Z",
    );

    git(r, &["checkout", "-q", "-b", "side"]);
    fs::write(r.join("side.txt"), "s\n").unwrap();
    git(r, &["add", "."]);
    git_at(
        r,
        &["commit", "-m", "side-work"],
        "Bob",
        "bob@example.org",
        "2022-06-01T00:00:00Z",
    );

    git(r, &["checkout", "-q", "main"]);
    fs::write(r.join("docs.md"), "d\n").unwrap();
    git(r, &["add", "."]);
    git_at(
        r,
        &["commit", "-m", "main-work"],
        "Ada",
        "ada@example.org",
        "2023-01-01T00:00:00Z",
    );
    git_at(
        r,
        &["merge", "--no-ff", "side", "-m", "merge-side"],
        "Ada",
        "ada@example.org",
        "2023-06-01T00:00:00Z",
    );

    // --since / --until / --author / --first-parent / --path pushdown into git log.
    assert_eq!(
        query(
            r,
            &[
                "--since",
                "2022-01-01T00:00:00Z",
                "--until",
                "2023-02-01T00:00:00Z",
                "select subject from commits order by subject",
            ],
        )["rows"],
        json!([{"subject": "main-work"}, {"subject": "side-work"}])
    );
    assert_eq!(
        query(r, &["--author", "Bob", "select subject from commits"])["rows"],
        json!([{"subject": "side-work"}])
    );
    assert_eq!(
        query(
            r,
            &[
                "--first-parent",
                "select subject from commits order by committed_at",
            ],
        )["rows"],
        json!([
            {"subject": "early"},
            {"subject": "main-work"},
            {"subject": "merge-side"}
        ])
    );
    // --path works from a subdirectory and filters both commits and changes.
    assert_eq!(
        query(
            &r.join("src"),
            &["--path", "src/a.rs", "select subject from commits"],
        )["rows"],
        json!([{"subject": "early"}])
    );

    // --markdown / --md escapes pipes and newlines and renders NULL as empty.
    let md = run(
        r,
        &[
            "--md",
            "select 'a|b' as col, 'line1\nline2' as multi, null as empty",
        ],
    );
    assert!(
        md.status.success(),
        "{}",
        String::from_utf8_lossy(&md.stderr)
    );
    assert_eq!(
        std::str::from_utf8(&md.stdout).unwrap(),
        "| col | multi | empty |\n| --- | --- | --- |\n| a\\|b | line1<br>line2 |  |\n"
    );
    assert!(
        run(r, &["--markdown", "schema", "commits"])
            .status
            .success()
    );

    // --no-header suppresses header rows for --tsv and --csv.
    let tsv = run(r, &["--tsv", "--no-header", "select 1 as a, 'x' as b"]);
    assert!(tsv.status.success());
    assert_eq!(std::str::from_utf8(&tsv.stdout).unwrap(), "1\tx\n");

    let csv = run(r, &["--csv", "--no-header", "select 1 as a, 'x' as b"]);
    assert!(csv.status.success());
    assert_eq!(std::str::from_utf8(&csv.stdout).unwrap(), "1,x\n");

    // completions works outside any git repo for bash, zsh, and fish; rejects unknown shells.
    let non_repo = tempfile::tempdir().unwrap();
    for (shell, marker) in [
        ("bash", "complete -F _askgit askgit"),
        ("zsh", "#compdef askgit"),
        ("fish", "complete -c askgit"),
    ] {
        let out = run(non_repo.path(), &["completions", shell]);
        assert!(
            out.status.success(),
            "{shell}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(std::str::from_utf8(&out.stdout).unwrap().contains(marker));
    }
    assert!(
        !run(non_repo.path(), &["completions", "tcsh"])
            .status
            .success()
    );
}

#[test]
fn multi_repo_queries_and_repl_timer_and_history() {
    use std::{fs, io::Write, process::Stdio};
    let root = tempfile::tempdir().unwrap();
    let alpha = root.path().join("alpha");
    let beta = root.path().join("beta");
    fs::create_dir(&alpha).unwrap();
    fs::create_dir(&beta).unwrap();
    fs::create_dir(root.path().join("not-a-repo")).unwrap();

    git(&alpha, &["init", "-q", "-b", "main"]);
    fs::write(alpha.join("app.rs"), "// TODO: alpha\n").unwrap();
    git(&alpha, &["add", "."]);
    git(&alpha, &["commit", "-m", "alpha-1"]);

    git(&beta, &["init", "-q", "-b", "main"]);
    fs::write(beta.join("lib.rs"), "// TODO: beta\n").unwrap();
    git(&beta, &["add", "."]);
    git(&beta, &["commit", "-m", "beta-1"]);
    git(&beta, &["commit", "--allow-empty", "-m", "beta-2"]);

    // Repeated --repo unions views and table functions with a leading repo column.
    let multi = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .args([
            "--repo",
            alpha.to_str().unwrap(),
            "--repo",
            beta.to_str().unwrap(),
            "--json",
            "select repo, count(*) as n from commits group by repo order by repo",
        ])
        .output()
        .unwrap();
    assert!(
        multi.status.success(),
        "{}",
        String::from_utf8_lossy(&multi.stderr)
    );
    let data: Value = serde_json::from_slice(&multi.stdout).unwrap();
    assert!(data["repo"].is_null());
    assert_eq!(data["repos"].as_array().unwrap().len(), 2);
    assert_eq!(
        data["rows"],
        json!([
            {"repo": "alpha", "n": 1},
            {"repo": "beta", "n": 2}
        ])
    );

    // --repos-dir discovers immediate child repos, skipping non-git directories, and supports grep().
    let dir_out = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .args([
            "--repos-dir",
            root.path().to_str().unwrap(),
            "--json",
            "select repo, path, line from grep('TODO') order by repo",
        ])
        .output()
        .unwrap();
    assert!(
        dir_out.status.success(),
        "{}",
        String::from_utf8_lossy(&dir_out.stderr)
    );
    let dir_data: Value = serde_json::from_slice(&dir_out.stdout).unwrap();
    assert_eq!(
        dir_data["rows"],
        json!([
            {"repo": "alpha", "path": "app.rs", "line": "// TODO: alpha"},
            {"repo": "beta", "path": "lib.rs", "line": "// TODO: beta"}
        ])
    );

    // repos view exposes attached repositories in both single-repo and multi-repo mode.
    let single_repos = query(&alpha, &["select repo from repos"]);
    assert_eq!(single_repos["rows"], json!([{"repo": "alpha"}]));

    // REPL .timer on and persistent ASKGIT_HISTORY file across sessions.
    let hist_file = root.path().join("repl.hist");
    let mut child = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .env("ASKGIT_HISTORY", &hist_file)
        .args(["--repo", alpha.to_str().unwrap(), "repl"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b".timer on\n.format tsv\nSELECT subject FROM commits;\n.history\n.quit\n")
        .unwrap();
    let repl_out = child.wait_with_output().unwrap();
    assert!(
        repl_out.status.success(),
        "{}",
        String::from_utf8_lossy(&repl_out.stderr)
    );
    let stdout = std::str::from_utf8(&repl_out.stdout).unwrap();
    assert!(stdout.contains("Timer is on."));
    assert!(stdout.contains("alpha-1"));
    assert!(stdout.contains("Time: "));
    assert!(stdout.contains("1  SELECT subject FROM commits;"));
    let saved = fs::read_to_string(&hist_file).unwrap();
    assert!(saved.contains("SELECT subject FROM commits;"));
}

#[test]
fn skill_command_prints_embedded_guide_without_repo() {
    let expected = include_str!("../skills/askgit/SKILL.md");
    let non_repo = tempfile::tempdir().unwrap();

    let plain = run(non_repo.path(), &["skill"]);
    assert!(
        plain.status.success(),
        "{}",
        String::from_utf8_lossy(&plain.stderr)
    );
    assert_eq!(std::str::from_utf8(&plain.stdout).unwrap(), expected);

    let as_json = query(non_repo.path(), &["skill"]);
    assert_eq!(as_json, json!({"skill": expected}));

    let help = Command::new(env!("CARGO_BIN_EXE_askgit"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(help.status.success());
    let help_text = std::str::from_utf8(&help.stdout).unwrap();
    assert!(help_text.contains("askgit skill"));
}
