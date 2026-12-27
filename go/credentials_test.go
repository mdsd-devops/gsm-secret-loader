package main

import (
	"bytes"
	"context"
	"crypto/rand"
	"crypto/rsa"
	"crypto/x509"
	"encoding/json"
	"encoding/pem"
	"errors"
	"os"
	"path/filepath"
	"strings"
	"testing"

	secretmanager "cloud.google.com/go/secretmanager/apiv1"
)

func TestServiceAccountFlag(t *testing.T) {
	const path = "/run/credentials/" + sensitive + ".json"
	t.Setenv("GOOGLE_APPLICATION_CREDENTIALS", "/app/credentials.json")
	var stderr bytes.Buffer
	var received string
	code := run([]string{"--service-account-file", path, "--secret", "A=" + first, "--", "/bin/sh"},
		&stderr, func(_ context.Context, file string) (*secretmanager.Client, error) {
			received = file
			return nil, errors.New(sensitive)
		})
	if code != 1 || received != path || !strings.Contains(stderr.String(), "service account") ||
		strings.Contains(stderr.String(), sensitive) {
		t.Fatalf("unexpected service account handling, exit %d, stderr %q", code, stderr.String())
	}
	if os.Getenv("GOOGLE_APPLICATION_CREDENTIALS") != "/app/credentials.json" {
		t.Fatal("launcher changed application credentials")
	}
}

// Construct the SDK client without making an RPC. The generated key has no
// associated Google account and the fixture lives only in the test directory.
func TestServiceAccountClient(t *testing.T) {
	dir := t.TempDir()
	key, err := rsa.GenerateKey(rand.Reader, 2048)
	if err != nil {
		t.Fatal(err)
	}
	data, err := json.Marshal(map[string]string{
		"type":         "service_account",
		"client_email": "offline@example.invalid",
		"project_id":   "demo-project",
		"private_key": string(pem.EncodeToMemory(&pem.Block{
			Type: "RSA PRIVATE KEY", Bytes: x509.MarshalPKCS1PrivateKey(key),
		})),
	})
	if err != nil {
		t.Fatal(err)
	}
	valid := filepath.Join(dir, "service-account.json")
	if err := os.WriteFile(valid, data, 0o600); err != nil {
		t.Fatal(err)
	}
	missing := filepath.Join(dir, "missing.json")
	t.Setenv("GOOGLE_APPLICATION_CREDENTIALS", missing)
	client, err := newClient(t.Context(), valid)
	if err != nil {
		t.Fatal("explicit service account should take precedence over ADC")
	}
	_ = client.Close()

	t.Setenv("GOOGLE_APPLICATION_CREDENTIALS", valid)
	client, err = newClient(t.Context(), "")
	if err != nil {
		t.Fatal("default client should still support ADC")
	}
	_ = client.Close()
	for _, tc := range []struct{ name, contents string }{
		{"missing.json", ""},
		{"malformed.json", "{"},
		{"user.json", `{"type":"authorized_user","client_id":"test","client_secret":"test","refresh_token":"test"}`},
	} {
		path := filepath.Join(dir, tc.name)
		if tc.contents != "" {
			if err := os.WriteFile(path, []byte(tc.contents), 0o600); err != nil {
				t.Fatal(err)
			}
		}
		if client, err := newClient(t.Context(), path); err == nil {
			_ = client.Close()
			t.Errorf("%s must fail even when ADC is available", tc.name)
		}
	}
}
