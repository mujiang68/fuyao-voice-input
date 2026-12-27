param([string]$Culture = "zh-CN")

# Persistent host around System.Speech (Windows built-in speech pack / desktop recognizer).
# Protocol: stdin lines  "start" | "stop" | "quit"
#           stdout lines JSON: {"type":"ready"|"started"|"partial"|"final"|"stopped"|"error", ...}
# Keep this file ASCII-only (Windows PowerShell 5.1 reads BOM-less files as ANSI).

$src = @'
using System;
using System.Globalization;
using System.Speech.Recognition;
using System.Text;

public static class WinDictationHost
{
    private static SpeechRecognitionEngine rec;

    private static string J(string s)
    {
        if (s == null) return "";
        return s.Replace("\\", "\\\\").Replace("\"", "\\\"").Replace("\r", "").Replace("\n", " ");
    }

    private static void Emit(string json)
    {
        Console.Out.WriteLine(json);
        Console.Out.Flush();
    }

    public static void Run(string culture)
    {
        try { Console.OutputEncoding = new UTF8Encoding(false); } catch { }
        try
        {
            rec = new SpeechRecognitionEngine(new CultureInfo(culture));
            rec.LoadGrammar(new DictationGrammar());
            rec.SetInputToDefaultAudioDevice();
            rec.SpeechRecognized += delegate(object s, SpeechRecognizedEventArgs e)
            {
                if (e.Result != null && !string.IsNullOrEmpty(e.Result.Text))
                {
                    Emit("{\"type\":\"final\",\"text\":\"" + J(e.Result.Text) + "\",\"confidence\":" + e.Result.Confidence.ToString("0.00", CultureInfo.InvariantCulture) + "}");
                }
            };
            rec.SpeechHypothesized += delegate(object s, SpeechHypothesizedEventArgs e)
            {
                if (e.Result != null && !string.IsNullOrEmpty(e.Result.Text))
                {
                    Emit("{\"type\":\"partial\",\"text\":\"" + J(e.Result.Text) + "\"}");
                }
            };
            rec.RecognizeCompleted += delegate(object s, RecognizeCompletedEventArgs e)
            {
                Emit("{\"type\":\"stopped\"}");
            };
            Emit("{\"type\":\"ready\"}");
        }
        catch (Exception ex)
        {
            Emit("{\"type\":\"error\",\"message\":\"" + J(ex.Message) + "\"}");
            return;
        }

        string line;
        while ((line = Console.In.ReadLine()) != null)
        {
            line = line.Trim().ToLowerInvariant();
            if (line == "start")
            {
                try
                {
                    rec.RecognizeAsync(RecognizeMode.Multiple);
                    Emit("{\"type\":\"started\"}");
                }
                catch (Exception ex)
                {
                    Emit("{\"type\":\"error\",\"message\":\"" + J(ex.Message) + "\"}");
                }
            }
            else if (line == "stop")
            {
                try { rec.RecognizeAsyncCancel(); } catch { }
            }
            else if (line == "quit")
            {
                try { rec.RecognizeAsyncCancel(); } catch { }
                break;
            }
        }
    }
}
'@

Add-Type -TypeDefinition $src -ReferencedAssemblies "System.Speech" -Language CSharp
[WinDictationHost]::Run($Culture)