{ fetchurl }:
{
  haas-ja = fetchurl {
    name = "Haas-616M-ja-v1.0-Q8_0.gguf";
    url = "https://huggingface.co/sakasegawa/Haas-ja-v1.0-GGUF/resolve/8cd7a68b89e6e602a8dbad980d0e048cdd998169/Haas-616M-ja-v1.0-Q8_0.gguf";
    sha256 = "cd5f60b2f1c411404b83fca4a65e3ce30a26d9e951b6a346529e65f22758afeb";
  };
  qwen3-asr-0_6b = fetchurl {
    name = "Qwen3-ASR-0.6B-Q8_0.gguf";
    url = "https://huggingface.co/sakasegawa/Qwen3-ASR-0.6B-GGUF/resolve/e6744a19008a6296a361d58868077101e85d210b/Qwen3-ASR-0.6B-Q8_0.gguf";
    sha256 = "416e10c15b4a3d9002bd337d18fc450233fdf68502b6e10d1379d2789838afd0";
  };
}
