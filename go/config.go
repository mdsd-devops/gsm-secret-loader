package main

import (
	"bytes"
	"errors"
	"fmt"
	"io"
	"os"
	"time"

	"go.yaml.in/yaml/v3"
)

// maxConfigSize bounds the file read. A mapping takes about 100 bytes, so
// 1 MiB holds thousands of them.
const maxConfigSize = 1 << 20

// entry is one mapping from the config file with the line of its name.
type entry struct {
	key, version string
	line         int
}

// fileConfig is the validated structure of a YAML config file.
// Names and references are checked later, together with --secret mappings.
type fileConfig struct {
	timeout *time.Duration
	entries []entry
}

// readConfig parses a YAML file of the form:
//
//	timeout: 45s            # optional
//	secrets:
//	  DB_PASSWORD: projects/PROJECT/secrets/ID/versions/VERSION
//
// Errors carry line numbers but never file content, because a mistake might
// put a secret value where a reference belongs.
func readConfig(path string) (fileConfig, error) {
	// #nosec G304 -- The operator supplies the path. The file holds references, never values.
	f, err := os.Open(path)
	if err != nil {
		return fileConfig{}, fmt.Errorf("cannot read config file: %w", err)
	}
	defer func() { _ = f.Close() }()
	data, err := io.ReadAll(io.LimitReader(f, maxConfigSize+1))
	if err != nil {
		return fileConfig{}, fmt.Errorf("cannot read config file: %w", err)
	}
	if len(data) > maxConfigSize {
		return fileConfig{}, errors.New("config file is larger than 1 MiB")
	}

	// Inspect the whole document before the decoder can apply YAML merges.
	var root yaml.Node
	dec := yaml.NewDecoder(bytes.NewReader(data))
	err = dec.Decode(&root)
	if errors.Is(err, io.EOF) {
		return fileConfig{}, errors.New("config file is empty")
	}
	// The YAML library quotes offending values in some errors, so report none of its text.
	if err != nil {
		return fileConfig{}, errors.New("invalid config YAML (check syntax)")
	}
	if err := dec.Decode(new(yaml.Node)); !errors.Is(err, io.EOF) {
		return fileConfig{}, errors.New("config file must contain exactly one YAML document")
	}
	if err := validateYAMLNode(&root); err != nil {
		return fileConfig{}, err
	}

	var doc struct {
		Timeout *time.Duration `yaml:"timeout"`
		Secrets yaml.Node      `yaml:"secrets"`
	}
	// Decode again to retain KnownFields validation and duration parsing.
	dec = yaml.NewDecoder(bytes.NewReader(data))
	dec.KnownFields(true)
	if err := dec.Decode(&doc); err != nil {
		return fileConfig{}, errors.New("invalid config YAML (check unknown or duplicate keys and timeout)")
	}

	cfg := fileConfig{timeout: doc.Timeout}
	if doc.Secrets.Kind != yaml.MappingNode {
		return fileConfig{}, errors.New(`config "secrets" must map variable names to version references`)
	}
	// Walking nodes instead of decoding to a map keeps file order and line numbers.
	// Duplicate names are caught later with the --secret mappings.
	pairs := doc.Secrets.Content
	for i := 0; i+1 < len(pairs); i += 2 {
		name, version := pairs[i], pairs[i+1]
		if name.Kind != yaml.ScalarNode || version.Kind != yaml.ScalarNode || version.ShortTag() != "!!str" {
			return fileConfig{}, fmt.Errorf("config line %d: expected a variable name and a string reference", name.Line)
		}
		cfg.entries = append(cfg.entries, entry{name.Value, version.Value, name.Line})
	}
	return cfg, nil
}

func validateYAMLNode(node *yaml.Node) error {
	if node.Anchor != "" || node.Kind == yaml.AliasNode || node.ShortTag() == "!!merge" {
		return fmt.Errorf("config line %d: YAML anchors, aliases and merge keys are unsupported", node.Line)
	}
	for _, child := range node.Content {
		if err := validateYAMLNode(child); err != nil {
			return err
		}
	}
	return nil
}
