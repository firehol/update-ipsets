package main

import (
	"crypto/sha256"
	"encoding/binary"
	"encoding/hex"
	"maps"
	"slices"

	"github.com/firehol/update-ipsets/pkg/asnloc"
	"github.com/firehol/update-ipsets/pkg/geoloc"
)

// Hash canonical IPv4 mappings, keeping the oracle response independent of
// dataset size. ASN MMDB paths point to the raw database expected by Open.
func provider(req request) response {
	hash := sha256.New()
	var count int64
	emit := func(lo, hi, asn uint32, label string) {
		var record [16]byte
		binary.LittleEndian.PutUint32(record[:], lo)
		binary.LittleEndian.PutUint32(record[4:], hi)
		binary.LittleEndian.PutUint32(record[8:], asn)
		binary.LittleEndian.PutUint32(record[12:], uint32(len(label)))
		_, _ = hash.Write(record[:])
		_, _ = hash.Write([]byte(label))
		count++
	}
	switch req.ProviderRole {
	case "geoip":
		data, err := geoloc.ParseFile(req.ProviderFormat, req.InputPath)
		if err != nil {
			return response{Failed: true}
		}
		for _, code := range slices.Sorted(maps.Keys(data.Sets)) {
			for r := range data.Sets[code].Iter() {
				emit(r.Lo, r.Hi, 0, code)
			}
		}
	case "asn":
		db, err := asnloc.Open(req.ProviderFormat, req.InputPath)
		if err != nil {
			return response{Failed: true}
		}
		ok := walkASN(db, emit)
		if db.Close() != nil || !ok {
			return response{Failed: true}
		}
	default:
		return response{Failed: true}
	}
	return response{Digest: hex.EncodeToString(hash.Sum(nil)), Length: count}
}

// Lookup includes gaps and may split identical values across MMDB networks.
// Compare maximal attributed runs. Go cannot distinguish a nameless AS0 from a gap.
func walkASN(db *asnloc.Database, emit func(uint32, uint32, uint32, string)) bool {
	var next, lo uint32
	var prior asnloc.Record
	for range 16_000_000 {
		record, network, err := db.Lookup(next)
		if err != nil || network.Lo > next || network.Hi < next {
			return false
		}
		if record != prior {
			if prior != (asnloc.Record{}) {
				emit(lo, next-1, prior.ASN, prior.Name)
			}
			prior, lo = record, next
		}
		if network.Hi == ^uint32(0) {
			if prior != (asnloc.Record{}) {
				emit(lo, network.Hi, prior.ASN, prior.Name)
			}
			return true
		}
		next = network.Hi + 1
	}
	return false
}
