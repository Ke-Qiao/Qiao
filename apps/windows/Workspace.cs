using System.Diagnostics;
using System.Security.Cryptography;

namespace Qiao;

// All Git writes happen in a private run directory. The original project's index,
// refs and hooks are never used for merging or for delivery.
internal sealed class Workspace(string root, string git)
{
    public string Main => Path.Combine(root, "work");
    public string Patch => Path.Combine(root, "changes.patch");
    public string Branch(int stage, int index) => Path.Combine(root, $"stage-{stage}-{index}");
    readonly Dictionary<string,string> baseline = new(StringComparer.OrdinalIgnoreCase);
    string first = "";

    async Task<string> Git(string cwd, CancellationToken token, params string[] args)
    {
        var info = new ProcessStartInfo(git) {
            CreateNoWindow = true, WorkingDirectory = cwd, UseShellExecute = false,
            RedirectStandardOutput = true, RedirectStandardError = true,
            StandardOutputEncoding = Encoding.UTF8, StandardErrorEncoding = Encoding.UTF8
        };
        foreach (var key in info.Environment.Keys.Where(k => k.StartsWith("GIT_", StringComparison.OrdinalIgnoreCase)).ToArray())
            info.Environment.Remove(key);
        info.Environment["GIT_CONFIG_NOSYSTEM"] = "1";
        info.Environment["GIT_CONFIG_GLOBAL"] = "NUL";
        info.Environment["GIT_TERMINAL_PROMPT"] = "0";
        info.Environment["GIT_OPTIONAL_LOCKS"] = "0";
        info.Environment["GIT_NO_LAZY_FETCH"] = "1";
        foreach (var arg in new[] {"-c","user.name=Qiao","-c","user.email=qiao@localhost","-c","core.autocrlf=false",
            "-c","core.fsmonitor=false","-c","core.hooksPath=NUL","-c","core.quotePath=false","-c","core.symlinks=false",
            "-c","core.longpaths=true","-c","commit.gpgSign=false","-c","gc.auto=0"}.Concat(args))
            info.ArgumentList.Add(arg);
        token.ThrowIfCancellationRequested();
        using var p = Process.Start(info)!;
        using var cancel = token.Register(() => Backend.Stop(p));
        var output = p.StandardOutput.ReadToEndAsync();
        var error = p.StandardError.ReadToEndAsync();
        await p.WaitForExitAsync();
        token.ThrowIfCancellationRequested();
        if (p.ExitCode != 0) throw new IOException(Text.Short(await error, 900));
        return await output;
    }

    static bool Skip(string name) => name.ToLowerInvariant() is
        ".git" or ".qiao" or ".svn" or ".hg" or ".ssh" or ".aws" or ".env" or ".npmrc" or ".pypirc" or
        "node_modules" or "target" or ".venv" or ".vs" or "__pycache__" or ".gradle" or ".next"
        || name.StartsWith(".env.", StringComparison.OrdinalIgnoreCase) && !name.Equals(".env.example", StringComparison.OrdinalIgnoreCase);

    static IEnumerable<string> Ordinary(string dir)
    {
        foreach (var file in Directory.EnumerateFileSystemEntries(dir))
        {
            if (Skip(Path.GetFileName(file))) continue;
            var attrs = File.GetAttributes(file);
            if (attrs.HasFlag(FileAttributes.ReparsePoint)) continue;
            if (attrs.HasFlag(FileAttributes.Directory))
            {
                foreach (var sub in Ordinary(file)) yield return sub;
            }
            else yield return file;
        }
    }

    static string SafePath(string dir, string relative)
    {
        if (!Path.IsPathFullyQualified(dir) || Path.IsPathRooted(relative))
            throw new IOException("路径不在项目内。");
        var file = Path.GetFullPath(dir);
        CheckLink(file);
        foreach (var part in relative.Split('/', '\\'))
        {
            if (part is "" or "." or ".." || part.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0 ||
                part.TrimEnd('.', ' ') != part || Skip(part) ||
                System.Text.RegularExpressions.Regex.IsMatch(part, @"^(?:git~1|con|prn|aux|nul|com\d|lpt\d)(?:\.|$)",
                    System.Text.RegularExpressions.RegexOptions.IgnoreCase))
                throw new IOException("不支持写入该路径  " + relative);
            file = Path.Combine(file, part);
            CheckLink(file);
        }
        return file;

        static void CheckLink(string path)
        {
            try
            {
                if (File.GetAttributes(path).HasFlag(FileAttributes.ReparsePoint))
                    throw new IOException("不支持符号链接或重解析点  " + path);
            }
            catch (Exception ex) when (ex is FileNotFoundException or DirectoryNotFoundException) { }
        }
    }

    public static string Hash(string file)
    {
        using var stream = File.OpenRead(file);
        return Convert.ToHexString(SHA256.HashData(stream));
    }

    public async Task Prepare(string project, CancellationToken ct)
    {
        Directory.CreateDirectory(root);
        await Git(root, ct, "init", "-q", "-b", "main", "--separate-git-dir", Path.Combine(root, "repo"), Main);
        if (project != "")
        {
            if (!Directory.Exists(project) || !Path.IsPathFullyQualified(project) || Path.GetPathRoot(project) == project ||
                Path.GetFullPath(root).StartsWith(Path.TrimEndingDirectorySeparator(project) + "\\", StringComparison.OrdinalIgnoreCase))
                throw new IOException("请选择独立的项目文件夹，不能包含运行库或使用整块磁盘。");
            var hasRepo = Directory.Exists(Path.Combine(project, ".git")) || File.Exists(Path.Combine(project, ".git"));
            var names = hasRepo ? (await Git(project, ct, "ls-files", "-z", "--cached", "--others", "--exclude-standard"))
                .Split('\0', StringSplitOptions.RemoveEmptyEntries) : null;
            await Task.Run(() =>
            {
                var files = names?.AsEnumerable() ?? Ordinary(project).Select(path => Path.GetRelativePath(project, path).Replace('\\','/'));
                long bytes = 0;
                foreach (var rel in files)
                {
                    ct.ThrowIfCancellationRequested();
                    if (rel.Split('/').Any(Skip)) continue;
                    var source = SafePath(project, rel);
                    if (Directory.Exists(source)) throw new IOException("暂不支持子模块  " + rel);
                    if (!File.Exists(source)) continue;
                    if (baseline.Count > 50000 || (bytes += new FileInfo(source).Length) > 1024L*1024*1024)
                        throw new IOException("快照超过 50,000 个文件或 1 GB，请选择更小的项目目录。");
                    var dest = SafePath(Main, rel);
                    Directory.CreateDirectory(Path.GetDirectoryName(dest)!);
                    File.Copy(source, dest);
                    File.SetAttributes(dest, FileAttributes.Normal);
                    baseline.Add(rel, Hash(dest));
                }
            }, ct);
        }
        await Git(Main, ct, "add", "-f", "-A", "--", ".");
        await Commit("Project snapshot", ct);
        first = (await Git(Main, ct, "rev-parse", "HEAD")).Trim();
    }

    public Task Commit(string title, CancellationToken ct) =>
        Git(Main, ct, "commit", "-q", "--allow-empty", "-m", title);
    public Task Fork(string dir, CancellationToken ct) =>
        Git(root, ct, "clone", "-q", "--no-hardlinks", "--separate-git-dir", dir + ".git", Main, dir);

    public async Task<string> Delta(string dir, string stageBase, CancellationToken ct)
    {
        await Git(dir, ct, "add", "-A", "--", ".");
        var patch = dir + ".patch";
        await Git(dir, ct, "diff", "--cached", "--no-ext-diff", "--binary", "--no-renames", "--output=" + patch, stageBase, "--");
        return patch;
    }

    public async Task Integrate(IEnumerable<string> patches, CancellationToken ct)
    {
        foreach (var patch in patches)
        {
            if (new FileInfo(patch).Length == 0) continue;
            await Git(Main, ct, "apply", "--index", "--whitespace=nowarn", "--", patch);
        }
        await Commit("Integrate stage", ct);
    }

    public async Task<string> Head(CancellationToken ct) => (await Git(Main, ct, "rev-parse", "HEAD")).Trim();

    public async Task Review(Run run, CancellationToken ct)
    {
        await Git(Main, ct, "diff", "--no-ext-diff", "--binary", "--no-renames", "--output=" + Patch, first, "HEAD", "--");
        var names = (await Git(Main, ct, "diff", "--name-only", "-z", "--no-renames", first, "HEAD", "--"))
            .Split('\0', StringSplitOptions.RemoveEmptyEntries);
        var changes = await Task.Run(() => names.Select(rel =>
        {
            ct.ThrowIfCancellationRequested();
            var source = SafePath(Main, rel);
            return new Change(rel, baseline.GetValueOrDefault(rel), File.Exists(source) ? Hash(source) : null);
        }).ToList(), ct);
        var info = new FileInfo(Patch);
        run.PatchHash = Hash(Patch);
        run.Diff = info.Length > 2_000_000 ? "补丁超过 2 MB，请导出完整补丁审阅。" : await File.ReadAllTextAsync(Patch, ct);
        run.Changes = changes;
        await Git(Main, ct, "diff", "--check", first, "HEAD", "--");
    }

    public async Task Restore(Run prior, string path, CancellationToken ct)
    {
        if (prior.Status!="待保存" || prior.Changes.Count==0 || prior.Changes.Any(c=>baseline.GetValueOrDefault(c.File)!=c.Before))
            throw new IOException("项目或交付状态已变化，已停止返工。");
        var input=Path.Combine(root,"previous.patch");
        File.Copy(path,input);
        if (Hash(input)!=prior.PatchHash) throw new IOException("上一轮补丁校验失败。");
        await Integrate([input],ct);
        var restored=new Run();
        await Review(restored,ct);
        if (!restored.Changes.SequenceEqual(prior.Changes))
            throw new IOException("恢复结果与上一轮不一致，已停止返工。");
    }

    public async Task ValidateClean(CancellationToken ct,string? expectedHead=null)
    {
        if ((expectedHead!=null && await Head(ct)!=expectedHead)
            || (await Git(Main, ct, "status", "--porcelain", "--untracked-files=all")).Length != 0)
            throw new IOException("检查或只读步骤修改了工作副本，已停止交付。");
    }

    // Preflight every file, including additions and deletions. File.Replace keeps the
    // previous version, so even an unexpected interruption leaves recoverable backups.
    public void Deliver(Run run)
    {
        if (run.Status != "待保存" || run.Changes.Count == 0 || !Directory.Exists(run.Project)
            || Hash(Patch) != run.PatchHash) throw new IOException("交付内容不完整或已变化。");
        var backup = Path.Combine(root, "backup-" + Guid.NewGuid().ToString("N"));
        var files = run.Changes.Select(change => (
            change, source: SafePath(Main, change.File), dest: SafePath(run.Project, change.File),
            old: SafePath(backup, change.File))).ToList();
        static void Expect(string path, string? hash)
        {
            if (Directory.Exists(path) || (File.Exists(path) ? Hash(path) : null) != hash)
                throw new IOException("文件已变化，为避免覆盖已停止保存  " + path);
        }
        foreach (var f in files) { Expect(f.source, f.change.After); Expect(f.dest, f.change.Before); }
        var undo = new Stack<Action>();
        try
        {
            foreach (var f in files)
            {
                Expect(SafePath(run.Project, f.change.File), f.change.Before);
                Directory.CreateDirectory(Path.GetDirectoryName(f.old)!);
                if (f.change.Before != null)
                {
                    File.Copy(f.dest, f.old);
                    Expect(f.old, f.change.Before);
                }
                Directory.CreateDirectory(Path.GetDirectoryName(f.dest)!);
                if (f.change.After == null) File.Delete(f.dest);
                else
                {
                    var temp = Path.Combine(Path.GetDirectoryName(f.dest)!, ".qiao-" + Guid.NewGuid().ToString("N"));
                    try
                    {
                        File.Copy(f.source, temp);
                        Expect(temp, f.change.After);
                        Expect(f.dest, f.change.Before);
                        File.Move(temp, f.dest, f.change.Before != null);
                    }
                    finally { if (File.Exists(temp)) File.Delete(temp); }
                }
                undo.Push(() => {
                    Expect(f.dest, f.change.After);
                    if (f.change.Before == null) File.Delete(f.dest);
                    else File.Copy(f.old, f.dest, true);
                });
            }
        }
        catch (Exception ex)
        {
            var restored = true;
            foreach (var rollback in undo) try { rollback(); } catch { restored = false; }
            throw new IOException(ex.Message + (restored ? "，已回滚本次写入。" : "，请检查备份  " + backup), ex);
        }
    }
}
