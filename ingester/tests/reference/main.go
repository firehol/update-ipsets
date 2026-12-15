// Processor compatibility oracle: execute the production Go streaming path.
package main

import (
	"context"
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"io"
	"os"
	"path/filepath"

	"github.com/firehol/update-ipsets/pkg/config"
	"github.com/firehol/update-ipsets/pkg/downloader"
	"github.com/firehol/update-ipsets/pkg/processor"
	dronebl "github.com/firehol/update-ipsets/tools/dronebl2ipsets"
)

type request struct {
	ProviderRole   string
	ProviderFormat string
	Steps          []config.ProcessorStep
	Input          []byte
	InputPath      string
	HashOnly       bool
	FinalSet       bool
	ArtifactParts  *[]string
}
type response struct {
	Output []int
	Failed bool
	Digest string
	Length int64
}

func run(req request) (reply response) {
	if req.ProviderRole != "" {
		return provider(req)
	}
	dir, err := os.MkdirTemp("", "processor-reference-")
	if err != nil {
		return response{Failed: true}
	}
	defer func() {
		if os.RemoveAll(dir) != nil {
			reply.Failed = true
		}
	}()
	src := filepath.Join(dir, "input")
	if err := writeInput(src, req); err != nil {
		return response{Failed: true}
	}
	var result string
	if req.ArtifactParts != nil {
		result, err = artifact(src, dir, *req.ArtifactParts)
	} else {
		result, err = processor.RunStream(context.Background(), req.Steps, src, dir)
	}
	if err != nil {
		return response{Failed: true}
	}
	if req.FinalSet {
		set, err := downloader.ParseProcessedFeedFile(context.Background(), "reference", result, 2)
		if err != nil {
			return response{Failed: true}
		}
		hash := sha256.New()
		for r := range set.Iter() {
			if r.Lo == 0 && (r.Hi == 0 || r.Hi == ^uint32(0)) {
				continue
			}
			var pair [8]byte
			binary.LittleEndian.PutUint32(pair[:4], r.Lo)
			binary.LittleEndian.PutUint32(pair[4:], r.Hi)
			_, _ = hash.Write(pair[:])
			reply.Length += 8
		}
		reply.Digest = hex.EncodeToString(hash.Sum(nil))
		return reply
	}
	if req.HashOnly {
		file, err := os.Open(result)
		if err != nil {
			return response{Failed: true}
		}
		hash := sha256.New()
		reply.Length, err = io.Copy(hash, file)
		closeErr := file.Close()
		reply.Failed = err != nil || closeErr != nil
		reply.Digest = hex.EncodeToString(hash.Sum(nil))
		return reply
	}
	data, err := os.ReadFile(result)
	for _, b := range data {
		reply.Output = append(reply.Output, int(b))
	}
	reply.Failed = err != nil
	return reply
}
func artifact(src, dir string, parts []string) (string, error) {
	input, err := os.Open(src)
	if err != nil {
		return "", err
	}
	parsed, err := dronebl.ParseBuildzone(input)
	closeErr := input.Close()
	if err != nil {
		return "", err
	}
	if closeErr != nil {
		return "", closeErr
	}
	sets := dronebl.BuildOutputs(parsed, []dronebl.OutputSpec{{Name: "result", Lists: parts}})
	path := filepath.Join(dir, "artifact-output")
	output, err := os.Create(path)
	if err != nil {
		return "", err
	}
	err = sets["result"].WriteCIDR(output)
	closeErr = output.Close()
	if err != nil {
		return "", err
	}
	return path, closeErr
}
func writeInput(dst string, req request) error {
	if req.InputPath == "" {
		return os.WriteFile(dst, req.Input, 0600)
	}
	input, err := os.Open(req.InputPath)
	if err != nil {
		return err
	}
	defer input.Close()
	output, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_EXCL, 0600)
	if err != nil {
		return err
	}
	_, err = io.Copy(output, input)
	closeErr := output.Close()
	if err != nil {
		return err
	}
	return closeErr
}
func main() {
	decoder := json.NewDecoder(os.Stdin)
	encoder := json.NewEncoder(os.Stdout)
	for {
		var req request
		if err := decoder.Decode(&req); err != nil {
			if err == io.EOF {
				return
			}
			os.Exit(2)
		}
		if encoder.Encode(run(req)) != nil {
			os.Exit(2)
		}
	}
}
