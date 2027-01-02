import { TextField, type TextFieldProps } from "../../kit/free/text-field-clean";

export function SecretField({ tr, ...props }: Omit<TextFieldProps, "type"> & { tr: (ko: string, en: string) => string }) {
  return <TextField type="password" size="lg" showLabel={tr("입력한 값 보기", "Show what you typed")} hideLabel={tr("입력한 값 숨기기", "Hide what you typed")} {...props} />;
}
