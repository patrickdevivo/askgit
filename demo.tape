# Record an AskGit demo GIF against kubernetes/kubernetes with Charm VHS
# (https://github.com/charmbracelet/vhs):
#   git clone --bare https://github.com/kubernetes/kubernetes.git /tmp/kubernetes.git
#   cd /tmp/kubernetes.git && vhs -o /path/to/askgit/assets/demo.gif /path/to/askgit/demo.tape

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
Type `export PS1="kubernetes $ " PS2=""`
Enter
Type "clear"
Enter
Sleep 200ms
Show

Sleep 400ms
Type "# Commits and contributors per year across all of Kubernetes history"
Enter
Sleep 400ms
Type `askgit "`
Enter
Type `  SELECT year(committed_at) AS yr,`
Enter
Type `         count(*) AS commits,`
Enter
Type `         count(DISTINCT author_email) AS authors`
Enter
Type `  FROM commits WHERE parent_count < 2`
Enter
Type `  GROUP BY yr ORDER BY yr DESC LIMIT 5"`
Enter
Sleep 4s

Ctrl+L
Sleep 300ms
Type "# Hottest files in the v1.37.0..v1.38.0 release"
Enter
Sleep 400ms
Type `askgit --rev v1.37.0..v1.38.0 "`
Enter
Type `  SELECT path, count(*) AS commits, count(DISTINCT author_email) AS authors`
Enter
Type `  FROM changes JOIN files USING (path) JOIN commits USING (commit_hash)`
Enter
Type `  GROUP BY path ORDER BY commits DESC LIMIT 5"`
Enter
Sleep 4s
