# Record a short AskGit demo GIF with Charm VHS (https://github.com/charmbracelet/vhs).
# Run from inside any Git repository with at least 20 commits:
#   vhs /path/to/askgit/demo.tape

Output demo.gif

Require askgit

Set Shell "bash"
Set FontSize 16
Set Width 1120
Set Height 520
Set Padding 24
Set WindowBar Colorful
Set BorderRadius 8
Set Theme "Catppuccin Mocha"
Set TypingSpeed 20ms

Hide
Type `export PS1="$ " PS2=""`
Enter
Type "clear"
Enter
Sleep 200ms
Show

Sleep 400ms
Type "# Which current files change most often?"
Enter
Sleep 400ms
Type `askgit "`
Enter
Type `  SELECT path, count(*) AS commits, count(DISTINCT author_email) AS authors`
Enter
Type `  FROM changes JOIN files USING (path) JOIN commits USING (commit_hash)`
Enter
Type `  GROUP BY path ORDER BY commits DESC`
Enter
Type `  LIMIT 5"`
Enter
Sleep 4s

Ctrl+L
Sleep 300ms
Type "# Biggest file changes in the last 20 commits"
Enter
Sleep 400ms
Type `askgit "`
Enter
Type `  SELECT status, path, additions, deletions`
Enter
Type `  FROM diff('HEAD~20', 'HEAD')`
Enter
Type `  ORDER BY coalesce(additions, 0) + coalesce(deletions, 0) DESC`
Enter
Type `  LIMIT 5"`
Enter
Sleep 4s
