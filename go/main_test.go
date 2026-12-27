package main

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"hash/crc32"
	"net"
	"os"
	"os/exec"
	"path/filepath"
	"slices"
	"strings"
	"sync/atomic"
	"testing"
	"time"

	secretmanager "cloud.google.com/go/secretmanager/apiv1"
	pb "cloud.google.com/go/secretmanager/apiv1/secretmanagerpb"
	"google.golang.org/api/option"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/status"
	"google.golang.org/grpc/test/bufconn"
)

const (
	first        = "projects/demo-project/secrets/db-password/versions/7"
	second       = "projects/123456/secrets/api_key/versions/latest"
	sensitive    = "synthetic-private-value"
	sensitiveKey = "syntheticPrivateValue"
)

func TestCLIValidation(t *testing.T) {
	for _, tc := range []struct {
		args string
		code int
	}{
		{"--help", 0},
		{"-- /bin/sh", 2},
		{"--secret A=" + first + " /bin/sh", 2},
		{"--secret A=" + first + " --", 2},
		{"--secret A=" + first + " --timeout 0s -- /bin/sh", 2},
		{"--service-account-file= --secret A=" + first + " -- /bin/sh", 2},
		{"--service-account-file a --service-account-file b --secret A=" + first + " -- /bin/sh", 2},
		{"--secret A=" + first + " --secret A=" + second + " -- /bin/sh", 2},
		{"--secret 2NAME=" + first + " -- /bin/sh", 2},
		{"--secret NAME=" + sensitive + " -- /bin/sh", 2},
		{"--secret NAME=" + first + "/extra -- /bin/sh", 2},
		{"--secret NAME=" + first + " -- /missing-application", 127},
	} {
		var stderr bytes.Buffer
		code := run(strings.Fields(tc.args), &stderr, func(context.Context, string) (*secretmanager.Client, error) {
			t.Fatal("unexpected client creation")
			return nil, nil
		})
		if code != tc.code || strings.Contains(stderr.String(), sensitive) {
			t.Errorf("%q: exit %d, stderr %q", tc.args, code, stderr.String())
		}
	}
}

func TestEnvironment(t *testing.T) {
	inherited := []string{"VAR=old", "OTHER=a=b", "VAR=older"}
	got := environment(inherited, map[string]string{"VAR": "new"})
	if !slices.Equal(got, []string{"OTHER=a=b", "VAR=new"}) || inherited[0] != "VAR=old" {
		t.Fatal("expected a new environment with every stale entry removed")
	}
}

func payload(value string) *pb.SecretPayload {
	data := []byte(value)
	checksum := int64(crc32.Checksum(data, crc32.MakeTable(crc32.Castagnoli)))
	return &pb.SecretPayload{Data: data, DataCrc32C: &checksum}
}

func TestInvalidPayload(t *testing.T) {
	corrupt := payload(sensitive)
	corrupt.Data[0] ^= 1
	for _, p := range []*pb.SecretPayload{nil, payload(""), payload("a\x00b"), {Data: []byte(sensitive)}, corrupt} {
		if value, err := decode(p); err == nil || value != "" || strings.Contains(err.Error(), sensitive) {
			t.Fatal("invalid payload was accepted or disclosed")
		}
	}
}

// Exercise the real Go client and RPC types without cloud access or credentials.
type testServer struct {
	pb.UnimplementedSecretManagerServiceServer
	latestReads atomic.Int32
}

func (s *testServer) AccessSecretVersion(ctx context.Context, req *pb.AccessSecretVersionRequest) (*pb.AccessSecretVersionResponse, error) {
	switch req.Name {
	case first:
		return &pb.AccessSecretVersionResponse{Payload: payload("  a=$HOME ' *\nline 2\n")}, nil
	case second:
		if s.latestReads.Add(1) != 1 {
			return nil, status.Error(codes.Internal, "latest read twice")
		}
		return &pb.AccessSecretVersionResponse{Payload: payload(sensitive)}, nil
	case "projects/demo-project/secrets/slow/versions/1":
		<-ctx.Done()
		return nil, ctx.Err()
	case "projects/demo-project/secrets/deadline/versions/1":
		return nil, status.Error(codes.DeadlineExceeded, sensitive)
	default:
		return nil, status.Error(codes.PermissionDenied, sensitive)
	}
}

func fakeClient(t *testing.T) clientFactory {
	listener := bufconn.Listen(1024 * 1024)
	server := grpc.NewServer()
	pb.RegisterSecretManagerServiceServer(server, &testServer{})
	go func() {
		if err := server.Serve(listener); err != nil && !errors.Is(err, grpc.ErrServerStopped) {
			t.Errorf("serve fake Secret Manager: %v", err)
		}
	}()
	t.Cleanup(server.Stop)
	return func(ctx context.Context, _ string) (*secretmanager.Client, error) {
		conn, err := grpc.NewClient("passthrough:///fake",
			grpc.WithTransportCredentials(insecure.NewCredentials()),
			grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
				return listener.DialContext(ctx)
			}))
		if err != nil {
			return nil, err
		}
		t.Cleanup(func() { _ = conn.Close() })
		return secretmanager.NewClient(ctx, option.WithGRPCConn(conn))
	}
}

func TestClientFailure(t *testing.T) {
	var stderr bytes.Buffer
	code := run([]string{"--secret", "A=" + first, "--", "/bin/sh"}, &stderr, func(context.Context, string) (*secretmanager.Client, error) {
		return nil, errors.New(sensitive)
	})
	if code != 1 || strings.Contains(stderr.String(), sensitive) {
		t.Fatalf("exit %d, stderr %q", code, stderr.String())
	}
}

// Launch in a separate process because a successful exec replaces the caller.
func TestLauncherProcess(t *testing.T) {
	if len(os.Args) > 2 && os.Args[2] == "--" {
		os.Exit(run(os.Args[3:], os.Stderr, fakeClient(t)))
	}
}

func launch(t *testing.T, args ...string) (int, int, string, string) {
	t.Helper()
	ctx, cancel := context.WithTimeout(t.Context(), 10*time.Second)
	defer cancel()
	binary, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	// #nosec G204 -- The executable is this test binary and all arguments come from test cases.
	cmd := exec.CommandContext(ctx, binary, append([]string{"-test.run=^TestLauncherProcess$", "--"}, args...)...)
	cmd.Env = append(os.Environ(), "DB_PASSWORD=stale", "TOKEN=stale", "UNCHANGED=ok")
	var stdout, stderr bytes.Buffer
	cmd.Stdout, cmd.Stderr = &stdout, &stderr
	if err := cmd.Run(); err != nil {
		var exit *exec.ExitError
		if !errors.As(err, &exit) {
			t.Fatal(err)
		}
	}
	return cmd.Process.Pid, cmd.ProcessState.ExitCode(), stdout.String(), stderr.String()
}

// Verify that the application sees exact values, its own arguments and the same PID.
func checkApp(t *testing.T, launcherArgs ...string) {
	t.Helper()
	const app = `[ "$DB_PASSWORD" = "  a=\$HOME ' *
line 2
" ] && [ "$TOKEN" = "synthetic-private-value" ] &&
[ "$COPY" = "$TOKEN" ] && [ "$UNCHANGED" = ok ] &&
[ "$#" = 3 ] && [ "$1" = "--timeout" ] && [ "$2" = "two words" ] && [ "$3" = "--" ] || exit 99
echo "$$"
exit 42`
	args := append(launcherArgs, "--", "/bin/sh", "-c", app, "app", "--timeout", "two words", "--")
	pid, code, stdout, stderr := launch(t, args...)
	if code != 42 || stdout != fmt.Sprintln(pid) || stderr != "" {
		t.Fatalf("expected PID %d and exit 42, got exit %d, stdout %q, stderr %q", pid, code, stdout, stderr)
	}
}

func TestExec(t *testing.T) {
	checkApp(t, "--secret", "DB_PASSWORD="+first, "--secret", "TOKEN="+second, "--secret", "COPY="+second)
}

func TestExecWithConfig(t *testing.T) {
	// Combine both sources and let --timeout override the file.
	path := writeConfig(t, "timeout: 1ms\nsecrets:\n  DB_PASSWORD: "+first+"\n  TOKEN: "+second+"\n")
	checkApp(t, "--timeout", "10s", "--config", path, "--secret", "COPY="+second)
}

func TestFailedReadPreventsExec(t *testing.T) {
	for _, tc := range []struct{ id, timeout, diagnostic string }{
		{"denied", "5s", "PermissionDenied"},
		{"deadline", "5s", "timed out"},
		{"slow", "100ms", "timed out"},
	} {
		_, code, stdout, stderr := launch(t, "--timeout", tc.timeout,
			"--secret", "DB_PASSWORD="+second, "--secret", "TOKEN=projects/demo-project/secrets/"+tc.id+"/versions/1",
			"--", "/bin/sh", "-c", "echo started")
		if code != 1 || stdout != "" || !strings.Contains(stderr, "TOKEN") ||
			!strings.Contains(stderr, tc.diagnostic) || strings.Contains(stderr, sensitive) {
			t.Fatalf("%s: exit %d, stdout %q, stderr %q", tc.id, code, stdout, stderr)
		}
	}
}

func writeConfig(t *testing.T, content string) string {
	t.Helper()
	path := filepath.Join(t.TempDir(), "secrets.yaml")
	if err := os.WriteFile(path, []byte(content), 0o600); err != nil {
		t.Fatal(err)
	}
	return path
}

func TestConfigFile(t *testing.T) {
	cmd := []string{"--", "/bin/sh"}
	ref := func(id string) string { return "projects/p/secrets/" + id + "/versions/1" }
	for _, tc := range []struct {
		name, file string
		args       []string
		secrets    []mapping
		timeout    time.Duration
	}{
		{name: "file order and timeout", file: "timeout: 45s\nsecrets:\n  B: " + ref("b") + "\n  A: " + ref("a") + "\n",
			secrets: []mapping{{"B", ref("b")}, {"A", ref("a")}}, timeout: 45 * time.Second},
		{name: "default timeout", file: "secrets:\n  A: " + ref("a") + "\n",
			secrets: []mapping{{"A", ref("a")}}, timeout: defaultTimeout},
		{name: "flags first then file", file: "secrets:\n  A: " + ref("a") + "\n", args: []string{"--secret", "Z=" + ref("z")},
			secrets: []mapping{{"Z", ref("z")}, {"A", ref("a")}}, timeout: defaultTimeout},
		{name: "flag timeout wins", file: "timeout: 45s\nsecrets:\n  A: " + ref("a") + "\n", args: []string{"--timeout", "5s"},
			secrets: []mapping{{"A", ref("a")}}, timeout: 5 * time.Second},
		{name: "quoted and commented", file: "# prod\nsecrets:\n  \"A\": '" + ref("a") + "' # pinned\n",
			secrets: []mapping{{"A", ref("a")}}, timeout: defaultTimeout},
		{name: "many", file: "secrets:\n" + manyEntries(500),
			secrets: manyMappings(500), timeout: defaultTimeout},
	} {
		t.Run(tc.name, func(t *testing.T) {
			args := append([]string{"--config", writeConfig(t, tc.file)}, append(tc.args, cmd...)...)
			cfg, err := parse(args)
			if err != nil || !slices.Equal(cfg.secrets, tc.secrets) || cfg.timeout != tc.timeout {
				t.Fatalf("got %+v, %v", cfg, err)
			}
		})
	}

	for _, tc := range []struct {
		name, file string
		args       []string
		want       string // expected text in the error, including any line number
	}{
		{"empty file", "", nil, "empty"},
		{"comments only", "# nothing\n", nil, "empty"},
		{"syntax error", "secrets: [\n", nil, "invalid config YAML"},
		{"unknown key", "secret:\n  A: " + ref("a") + "\n", nil, "invalid config YAML"},
		{"unknown key next to secrets", "secrets:\n  A: " + ref("a") + "\nextra: 1\n", nil, "invalid config YAML"},
		{"duplicate top-level key", "secrets:\n  A: " + ref("a") + "\nsecrets:\n  B: " + ref("b") + "\n", nil, "invalid config YAML"},
		{"two documents", "secrets:\n  A: " + ref("a") + "\n---\nsecrets:\n  B: " + ref("b") + "\n", nil, "exactly one"},
		{"missing secrets", "timeout: 5s\n", nil, `"secrets" must map`},
		{"null secrets", "secrets:\n", nil, `"secrets" must map`},
		{"secrets list", "secrets:\n  - A=" + ref("a") + "\n", nil, `"secrets" must map`},
		{"no entries", "secrets: {}\n", nil, "at least one secret"},
		{"zero timeout", "timeout: 0s\nsecrets:\n  A: " + ref("a") + "\n", nil, "positive timeout"},
		{"negative timeout", "timeout: -5s\nsecrets:\n  A: " + ref("a") + "\n", nil, "positive timeout"},
		{"integer timeout", "timeout: 30\nsecrets:\n  A: " + ref("a") + "\n", nil, "invalid config YAML"},
		{"bad timeout", "timeout: soon\nsecrets:\n  A: " + ref("a") + "\n", nil, "invalid config YAML"},
		{"bad name", "secrets:\n  A: " + ref("a") + "\n  2B: " + ref("b") + "\n", nil, "config line 3: invalid environment variable name"},
		{"bad reference", "secrets:\n  A: " + ref("a") + "\n  B: " + sensitive + "\n", nil, "config line 3: invalid secret version reference"},
		{"duplicate in file", "secrets:\n  A: " + ref("a") + "\n  A: " + ref("b") + "\n", nil, "config line 3: duplicate environment variable"},
		{"duplicate across sources", "secrets:\n  A: " + ref("a") + "\n", []string{"--secret", "A=" + ref("b")}, "config line 2: duplicate environment variable"},
		{"number value", "secrets:\n  A: 123\n", nil, "config line 2: expected"},
		{"null value", "secrets:\n  A:\n", nil, "config line 2: expected"},
		{"nested value", "secrets:\n  A:\n    B: " + ref("b") + "\n", nil, "config line 2: expected"},
		{"list value", "secrets:\n  A: [" + sensitive + "]\n", nil, "config line 2: expected"},
		{"unused anchor", "secrets:\n  A: &x " + ref("a") + "\n", nil, "config line 2: YAML anchors"},
		{"alias value", "secrets:\n  A: &x " + ref("a") + "\n  B: *x\n", nil, "config line 2: YAML anchors"},
		{"merge key", "secrets:\n  <<: {A: " + ref("a") + "}\n", nil, "config line 2: YAML anchors"},
		{"top-level merge", "<<: {secrets: {A: " + ref("a") + "}}\nsecrets:\n  B: " + ref("b") + "\n", nil, "config line 1: YAML anchors"},
		{"malformed reference with sensitive key", "secrets:\n  " + sensitiveKey + ": PASSWORD\n", nil, "config line 2: invalid secret version reference"},
		{"duplicate sensitive key", "secrets:\n  " + sensitiveKey + ": " + ref("a") + "\n  " + sensitiveKey + ": " + ref("b") + "\n", nil, "config line 3: duplicate environment variable"},
		{"complex key", "secrets:\n  ? [" + sensitive + "]\n  : " + ref("a") + "\n", nil, "config line 2: expected"},
		{"repeated config", "secrets:\n  A: " + ref("a") + "\n", []string{"--config", "other.yaml"}, "invalid flag"},
		{"large file", "secrets:\n  A: " + ref("a") + "\n# " + strings.Repeat("x", maxConfigSize), nil, "larger than"},
	} {
		t.Run(tc.name, func(t *testing.T) {
			args := append([]string{"--config", writeConfig(t, tc.file)}, append(tc.args, "--", "/bin/sh")...)
			_, err := parse(args)
			if err == nil || !strings.Contains(err.Error(), tc.want) ||
				strings.Contains(err.Error(), sensitive) || strings.Contains(err.Error(), sensitiveKey) {
				t.Fatalf("want error containing %q, got %v", tc.want, err)
			}
		})
	}

	t.Run("missing file", func(t *testing.T) {
		_, err := parse(append([]string{"--config", filepath.Join(t.TempDir(), "absent.yaml")}, cmd...))
		if err == nil || !strings.Contains(err.Error(), "cannot read config file") {
			t.Fatalf("got %v", err)
		}
	})
	t.Run("directory", func(t *testing.T) {
		_, err := parse(append([]string{"--config", t.TempDir()}, cmd...))
		if err == nil || !strings.Contains(err.Error(), "cannot read config file") {
			t.Fatalf("got %v", err)
		}
	})
	t.Run("empty path", func(t *testing.T) {
		if _, err := parse(append([]string{"--config", ""}, cmd...)); err == nil {
			t.Fatal("expected an error")
		}
	})
}

func manyEntries(n int) string {
	var b strings.Builder
	for _, m := range manyMappings(n) {
		b.WriteString("  " + m.key + ": " + m.version + "\n")
	}
	return b.String()
}

func manyMappings(n int) []mapping {
	out := make([]mapping, n)
	for i := range out {
		out[i] = mapping{fmt.Sprintf("SECRET_%03d", i), fmt.Sprintf("projects/p/secrets/s%d/versions/latest", i)}
	}
	return out
}

func TestConfigWithServiceAccountFile(t *testing.T) {
	path := writeConfig(t, "secrets:\n  A: "+first+"\n")
	cfg, err := parse([]string{"--service-account-file", "/run/key.json", "--config", path, "--", "/bin/sh"})
	if err != nil || cfg.serviceAccountFile != "/run/key.json" || !slices.Equal(cfg.secrets, []mapping{{"A", first}}) {
		t.Fatalf("got %+v, %v", cfg, err)
	}
}
