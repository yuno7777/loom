// Compiled zero-dependency Go keep-alive load generator for Loom data-plane benchmarks (LOOM-EVAL-004).
// Eliminates Python GIL and HTTP/1.0 bottlenecks while measuring end-to-end p50/p95/p99/p99.9,
// SSE TTFT & ITL distributions, cache hit/L1/coalesced/miss breakdowns, and HTTP status codes.
package main

import (
	"bufio"
	"bytes"
	"encoding/json"
	"flag"
	"fmt"
	"io"
	"math"
	"net/http"
	"os"
	"sort"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

type BenchResult struct {
	Mode              string         `json:"mode"`
	URL               string         `json:"url"`
	TotalRequests     int            `json:"total_requests"`
	Concurrency       int            `json:"concurrency"`
	ElapsedSeconds    float64        `json:"elapsed_seconds"`
	RPS               float64        `json:"rps"`
	StatusCounts      map[int]int    `json:"status_counts"`
	TransportErrors   int64          `json:"transport_errors"`
	CacheHeaderCounts map[string]int `json:"cache_header_counts"`
	CacheLayerCounts  map[string]int `json:"cache_layer_counts"`
	LatencyMs         Percentiles    `json:"latency_ms"`
	SSETTFTMs         *Percentiles   `json:"sse_ttft_ms,omitempty"`
	SSEITLMs          *Percentiles   `json:"sse_itl_ms,omitempty"`
	SSETruncated      int64          `json:"sse_truncated"`
}

type Percentiles struct {
	Mean  float64 `json:"mean"`
	P50   float64 `json:"p50"`
	P95   float64 `json:"p95"`
	P99   float64 `json:"p99"`
	P999  float64 `json:"p999"`
	Max   float64 `json:"max"`
	Count int     `json:"count"`
}

func computePercentiles(vals []float64) Percentiles {
	if len(vals) == 0 {
		return Percentiles{}
	}
	sort.Float64s(vals)
	sum := 0.0
	for _, v := range vals {
		sum += v
	}
	at := func(p float64) float64 {
		idx := int(math.Ceil((p/100.0)*float64(len(vals)))) - 1
		if idx < 0 {
			idx = 0
		}
		if idx >= len(vals) {
			idx = len(vals) - 1
		}
		return math.Round(vals[idx]*1000) / 1000
	}
	return Percentiles{
		Mean:  math.Round((sum/float64(len(vals)))*1000) / 1000,
		P50:   at(50),
		P95:   at(95),
		P99:   at(99),
		P999:  at(99.9),
		Max:   math.Round(vals[len(vals)-1]*1000) / 1000,
		Count: len(vals),
	}
}

type multiHeader []string

func (m *multiHeader) String() string { return strings.Join(*m, ", ") }
func (m *multiHeader) Set(val string) error {
	*m = append(*m, val)
	return nil
}

func main() {
	url := flag.String("url", "http://127.0.0.1:8080/v1/chat/completions", "Target endpoint URL")
	mode := flag.String("mode", "json", "Benchmark mode: json | sse | zipf")
	requests := flag.Int("requests", 10000, "Total requests to send (or 0 to use corpus length)")
	concurrency := flag.Int("concurrency", 64, "Concurrent keep-alive worker goroutines")
	bodyFile := flag.String("body-file", "", "Path to JSON request payload file (json/sse modes)")
	corpusFile := flag.String("corpus-file", "", "Path to JSONL prompt corpus file (zipf mode)")
	timeoutSec := flag.Int("timeout-sec", 30, "Per-request timeout seconds")
	var extraHeaders multiHeader
	flag.Var(&extraHeaders, "header", "Extra HTTP header 'Key: Value' (repeatable)")
	flag.Parse()

	var payloads [][]byte
	if *corpusFile != "" {
		raw, err := os.ReadFile(*corpusFile)
		if err != nil {
			fmt.Fprintf(os.Stderr, "failed reading corpus file: %v\n", err)
			os.Exit(1)
		}
		for _, line := range strings.Split(string(raw), "\n") {
			trimmed := strings.TrimSpace(line)
			if trimmed != "" {
				payloads = append(payloads, []byte(trimmed))
			}
		}
	} else if *bodyFile != "" {
		raw, err := os.ReadFile(*bodyFile)
		if err != nil {
			fmt.Fprintf(os.Stderr, "failed reading body file: %v\n", err)
			os.Exit(1)
		}
		payloads = append(payloads, raw)
	} else {
		streamFlag := *mode == "sse"
		defaultBody := fmt.Sprintf(`{"model":"auto","stream":%t,"messages":[{"role":"user","content":"What is the capital of Japan?"}]}`, streamFlag)
		payloads = append(payloads, []byte(defaultBody))
	}

	totalReqs := *requests
	if totalReqs <= 0 {
		totalReqs = len(payloads)
	}
	if totalReqs <= 0 {
		fmt.Fprintln(os.Stderr, "no requests to run")
		os.Exit(1)
	}

	parsedHeaders := make([][2]string, 0, len(extraHeaders))
	for _, h := range extraHeaders {
		if k, v, ok := strings.Cut(h, ":"); ok {
			parsedHeaders = append(parsedHeaders, [2]string{strings.TrimSpace(k), strings.TrimSpace(v)})
		}
	}

	transport := &http.Transport{
		MaxIdleConns:        *concurrency * 2,
		MaxIdleConnsPerHost: *concurrency * 2,
		MaxConnsPerHost:     *concurrency * 2,
		IdleConnTimeout:     90 * time.Second,
		DisableCompression:  true,
	}
	client := &http.Client{
		Transport: transport,
		Timeout:   time.Duration(*timeoutSec) * time.Second,
	}

	var nextIdx int64
	var transportErrs int64
	var sseTruncated int64
	var mu sync.Mutex
	statusCounts := make(map[int]int)
	cacheCounts := make(map[string]int)
	layerCounts := make(map[string]int)
	latencies := make([]float64, 0, totalReqs)
	ttfts := make([]float64, 0)
	itls := make([]float64, 0)

	startWall := time.Now()
	var wg sync.WaitGroup
	workers := *concurrency
	if workers > totalReqs {
		workers = totalReqs
	}

	for w := 0; w < workers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			localLats := make([]float64, 0, totalReqs/workers+16)
			localTTFTs := make([]float64, 0)
			localITLs := make([]float64, 0)
			localStatus := make(map[int]int)
			localCache := make(map[string]int)
			localLayer := make(map[string]int)

			for {
				idx := int(atomic.AddInt64(&nextIdx, 1) - 1)
				if idx >= totalReqs {
					break
				}
				body := payloads[idx%len(payloads)]
				req, err := http.NewRequest(http.MethodPost, *url, bytes.NewReader(body))
				if err != nil {
					atomic.AddInt64(&transportErrs, 1)
					continue
				}
				req.Header.Set("Content-Type", "application/json")
				for _, kv := range parsedHeaders {
					req.Header.Set(kv[0], kv[1])
				}

				t0 := time.Now()
				resp, err := client.Do(req)
				if err != nil {
					atomic.AddInt64(&transportErrs, 1)
					continue
				}
				localStatus[resp.StatusCode]++
				if ch := resp.Header.Get("X-Loom-Cache"); ch != "" {
					localCache[ch]++
				}
				if cl := resp.Header.Get("X-Loom-Cache-Layer"); cl != "" {
					localLayer[cl]++
				}

				if *mode == "sse" && resp.StatusCode == http.StatusOK {
					scanner := bufio.NewScanner(resp.Body)
					buf := make([]byte, 0, 64*1024)
					scanner.Buffer(buf, 1024*1024)
					var lastTok time.Time
					sawFirst := false
					sawDone := false
					for scanner.Scan() {
						line := scanner.Text()
						if !strings.HasPrefix(line, "data:") {
							continue
						}
						data := strings.TrimSpace(strings.TrimPrefix(line, "data:"))
						now := time.Now()
						if data == "[DONE]" {
							sawDone = true
							break
						}
						if !sawFirst {
							localTTFTs = append(localTTFTs, float64(now.Sub(t0).Microseconds())/1000.0)
							sawFirst = true
							lastTok = now
						} else {
							localITLs = append(localITLs, float64(now.Sub(lastTok).Microseconds())/1000.0)
							lastTok = now
						}
					}
					_, _ = io.Copy(io.Discard, resp.Body)
					_ = resp.Body.Close()
					if !sawDone {
						atomic.AddInt64(&sseTruncated, 1)
					}
				} else {
					_, _ = io.Copy(io.Discard, resp.Body)
					_ = resp.Body.Close()
				}
				localLats = append(localLats, float64(time.Since(t0).Microseconds())/1000.0)
			}

			mu.Lock()
			latencies = append(latencies, localLats...)
			ttfts = append(ttfts, localTTFTs...)
			itls = append(itls, localITLs...)
			for k, v := range localStatus {
				statusCounts[k] += v
			}
			for k, v := range localCache {
				cacheCounts[k] += v
			}
			for k, v := range localLayer {
				layerCounts[k] += v
			}
			mu.Unlock()
		}()
	}

	wg.Wait()
	elapsed := time.Since(startWall).Seconds()

	out := BenchResult{
		Mode:              *mode,
		URL:               *url,
		TotalRequests:     totalReqs,
		Concurrency:       workers,
		ElapsedSeconds:    math.Round(elapsed*10000) / 10000,
		RPS:               math.Round((float64(totalReqs)/math.Max(elapsed, 1e-6))*100) / 100,
		StatusCounts:      statusCounts,
		TransportErrors:   transportErrs,
		CacheHeaderCounts: cacheCounts,
		CacheLayerCounts:  layerCounts,
		LatencyMs:         computePercentiles(latencies),
		SSETruncated:      sseTruncated,
	}
	if len(ttfts) > 0 {
		p := computePercentiles(ttfts)
		out.SSETTFTMs = &p
	}
	if len(itls) > 0 {
		p := computePercentiles(itls)
		out.SSEITLMs = &p
	}

	enc := json.NewEncoder(os.Stdout)
	enc.SetIndent("", "  ")
	_ = enc.Encode(out)
}
