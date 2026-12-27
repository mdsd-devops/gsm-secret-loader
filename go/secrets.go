package main

import (
	"bytes"
	"context"
	"errors"
	"fmt"
	"hash/crc32"
	"log/slog"

	secretmanager "cloud.google.com/go/secretmanager/apiv1"
	pb "cloud.google.com/go/secretmanager/apiv1/secretmanagerpb"
	"google.golang.org/api/option"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/status"
)

type clientFactory func(context.Context, string) (*secretmanager.Client, error)

func newClient(ctx context.Context, serviceAccountFile string) (*secretmanager.Client, error) {
	// Suppress SDK request/response logs even when debug logging is enabled.
	opts := []option.ClientOption{option.WithLogger(slog.New(slog.DiscardHandler))}
	if serviceAccountFile != "" {
		opts = append(opts, option.WithAuthCredentialsFile(option.ServiceAccount, serviceAccountFile))
	}
	return secretmanager.NewClient(ctx, opts...)
}

func load(ctx context.Context, cfg config, connect clientFactory) (map[string]string, error) {
	client, err := connect(ctx, cfg.serviceAccountFile)
	if err != nil {
		if cfg.serviceAccountFile != "" {
			return nil, errors.New("cannot initialize Secret Manager client, check the service account key file")
		}
		return nil, errors.New("cannot initialize Secret Manager client, check Application Default Credentials")
	}
	defer func() { _ = client.Close() }()

	cache := make(map[string]string)
	values := make(map[string]string)
	for _, m := range cfg.secrets {
		value, ok := cache[m.version]
		if !ok {
			resp, err := client.AccessSecretVersion(ctx, &pb.AccessSecretVersionRequest{Name: m.version})
			if err != nil {
				// Only emit a stable status code. Backend messages may contain sensitive data.
				// The RPC may report its deadline before the local timer fires.
				if ctx.Err() != nil || status.Code(err) == codes.DeadlineExceeded {
					return nil, fmt.Errorf("%s: secret loading timed out", m.key)
				}
				return nil, fmt.Errorf("%s: Secret Manager access failed (%s)", m.key, status.Code(err))
			}
			value, err = decode(resp.GetPayload())
			if err != nil {
				return nil, fmt.Errorf("%s: %w", m.key, err)
			}
			cache[m.version] = value
		}
		values[m.key] = value
	}
	return values, nil
}

func decode(payload *pb.SecretPayload) (string, error) {
	data := payload.GetData()
	if len(data) == 0 {
		return "", errors.New("empty secret payload")
	}
	if payload.DataCrc32C == nil || int64(crc32.Checksum(data, crc32.MakeTable(crc32.Castagnoli))) != payload.GetDataCrc32C() {
		return "", errors.New("missing or invalid CRC32C checksum")
	}
	if bytes.IndexByte(data, 0) >= 0 {
		return "", errors.New("secret contains a NUL byte")
	}
	return string(data), nil
}
