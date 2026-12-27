// Command secret-loader starts a program with secrets from Google Cloud Secret Manager.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"os/exec"
	"regexp"
	"slices"
	"strings"
	"syscall"
	"time"
)

const usage = `Usage: secret-loader [--service-account-file PATH] [--config FILE] [--secret ENV=projects/PROJECT/secrets/ID/versions/VERSION ...] [--timeout 30s] -- COMMAND [ARG...]

Use Application Default Credentials unless a service account JSON key file is specified.
Use a positive version number or latest. The timeout covers all secret reads.
Pass only references. The application receives values in its environment.
Give at least one secret with --secret, --config or both. A config file is YAML:

  timeout: 45s            # optional, --timeout takes precedence
  secrets:
    ENV: projects/PROJECT/secrets/ID/versions/VERSION`

const defaultTimeout = 30 * time.Second

var (
	envName     = regexp.MustCompile(`^[A-Za-z_][A-Za-z0-9_]*$`)
	versionName = regexp.MustCompile(`^projects/[a-zA-Z0-9.:-]+/secrets/[a-zA-Z0-9_-]+/versions/([1-9][0-9]*|latest)$`)

	errName      = errors.New("invalid environment variable name")
	errReference = errors.New("invalid secret version reference")
	errDuplicate = errors.New("duplicate environment variable")
)

type mapping struct {
	key     string
	version string
}

type config struct {
	serviceAccountFile string
	secrets            []mapping
	timeout            time.Duration
	command            []string
}

func parse(args []string) (config, error) {
	var cfg config
	flags := flag.NewFlagSet("secret-loader", flag.ContinueOnError)
	// Flag errors can include the raw argument, even an accidentally supplied value.
	flags.SetOutput(io.Discard)
	flags.DurationVar(&cfg.timeout, "timeout", defaultTimeout, "total secret loading timeout")
	flags.Func("service-account-file", "path to a service account JSON key", func(path string) error {
		if strings.TrimSpace(path) == "" || cfg.serviceAccountFile != "" {
			return errors.New("expected one nonempty service account file path")
		}
		cfg.serviceAccountFile = path
		return nil
	})
	seen := make(map[string]bool)
	// An operator could paste a secret into either field.
	add := func(key, version string) error {
		switch {
		case !envName.MatchString(key):
			return errName
		case !versionName.MatchString(version):
			return errReference
		case seen[key]:
			return errDuplicate
		}
		seen[key] = true
		cfg.secrets = append(cfg.secrets, mapping{key, version})
		return nil
	}
	flags.Func("secret", "ENV=version-reference", func(arg string) error {
		key, version, _ := strings.Cut(arg, "=")
		return add(key, version)
	})
	var configPath string
	flags.Func("config", "YAML file of secret references", func(arg string) error {
		if arg == "" || configPath != "" {
			return errors.New("empty or repeated config path")
		}
		configPath = arg
		return nil
	})

	if i := slices.Index(args, "--"); i >= 0 {
		cfg.command = args[i+1:]
		args = args[:i]
	}
	if err := flags.Parse(args); err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return cfg, flag.ErrHelp
		}
		return cfg, errors.New("invalid flag or secret mapping (check names, versions and duplicates)")
	}
	if flags.NArg() != 0 || len(cfg.command) == 0 || cfg.command[0] == "" {
		return cfg, errors.New("expected -- followed by a command")
	}
	if configPath != "" {
		file, err := readConfig(configPath)
		if err != nil {
			return cfg, err
		}
		for _, e := range file.entries {
			if err := add(e.key, e.version); err != nil {
				return cfg, fmt.Errorf("config line %d: %w", e.line, err)
			}
		}
		timeoutFlagSet := false
		flags.Visit(func(f *flag.Flag) { timeoutFlagSet = timeoutFlagSet || f.Name == "timeout" })
		if file.timeout != nil && !timeoutFlagSet {
			cfg.timeout = *file.timeout
		}
	}
	if len(cfg.secrets) == 0 || cfg.timeout <= 0 {
		return cfg, errors.New("at least one secret (--secret or --config) and a positive timeout are required")
	}
	return cfg, nil
}

func environment(inherited []string, values map[string]string) []string {
	env := make([]string, 0, len(inherited)+len(values))
	for _, entry := range inherited {
		key, _, _ := strings.Cut(entry, "=")
		if _, replaced := values[key]; !replaced {
			env = append(env, entry)
		}
	}
	for key, value := range values {
		env = append(env, key+"="+value)
	}
	return env
}

func run(args []string, stderr io.Writer, connect clientFactory) int {
	cfg, err := parse(args)
	if errors.Is(err, flag.ErrHelp) {
		_, _ = fmt.Fprintln(stderr, usage)
		return 0
	}
	if err != nil {
		_, _ = fmt.Fprintf(stderr, "secret-loader: %v\n%s\n", err, usage)
		return 2
	}
	path, err := exec.LookPath(cfg.command[0])
	if err != nil {
		_, _ = fmt.Fprintln(stderr, "secret-loader: cannot resolve executable, check path and permissions")
		if errors.Is(err, exec.ErrNotFound) || errors.Is(err, os.ErrNotExist) {
			return 127
		}
		return 126
	}

	ctx, cancel := context.WithTimeout(context.Background(), cfg.timeout)
	defer cancel()
	values, err := load(ctx, cfg, connect)
	if err != nil {
		_, _ = fmt.Fprintln(stderr, "secret-loader:", err)
		return 1
	}
	if ctx.Err() != nil {
		_, _ = fmt.Fprintln(stderr, "secret-loader: secret loading timed out")
		return 1
	}
	// On success exec replaces this process. All client cleanup happens in load.
	// #nosec G204 -- The operator supplies the command. Secret values only enter the environment.
	err = syscall.Exec(path, cfg.command, environment(os.Environ(), values))
	_, _ = fmt.Fprintln(stderr, "secret-loader: cannot execute application:", err)
	return 126
}

func main() {
	os.Exit(run(os.Args[1:], os.Stderr, newClient))
}
