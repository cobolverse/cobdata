// Each example is a copybook and its records as JSON; the page makes the COBOL
// file from them with cobdata itself. `when` is one --when rule per line.
export const examples = [
  {
    id: 'orders', name: 'Orders: packed decimals, a REDEFINES, a table that varies', encoding: 'cp037', recfm: 'vb',
    when: 'CARD-DETAIL: PAY-BY-CARD\nTRANSFER-DETAIL: PAY-BY-TRANSFER',
    copybook: `01  ORDER-REC.
    05  ORDER-ID            PIC 9(8) COMP.
    05  CUSTOMER.
        10  CUST-NAME       PIC X(16).
        10  COUNTRY         PIC XX.
    05  TOTAL               PIC S9(7)V99 COMP-3.
    05  WEIGHT              COMP-1.
    05  PAY-TYPE            PIC X.
        88  PAY-BY-CARD     VALUE 'C'.
        88  PAY-BY-TRANSFER VALUE 'T'.
    05  CARD-DETAIL.
        10  CARD-LAST-4     PIC 9(4).
        10  CARD-EXPIRES    PIC 9(4).
    05  TRANSFER-DETAIL REDEFINES CARD-DETAIL.
        10  BANK-CODE       PIC X(4).
        10  TRANSFER-REF    PIC S9(7) COMP-3.
    05  LINE-COUNT          PIC S9(4) COMP.
    05  ORDER-LINE OCCURS 0 TO 4 TIMES
            DEPENDING ON LINE-COUNT.
        10  SKU             PIC X(6).
        10  QTY             PIC S9(3).
        10  PRICE           PIC S9(5)V99 COMP-3.
`,
    json: `{"order_id":10001,"customer":{"cust_name":"Ada Lovelace","country":"GB"},"total":179.92,"weight":2.5,"pay_type":"C","card_detail":{"card_last_4":4242,"card_expires":1228},"line_count":2,"order_line":[{"sku":"CB1001","qty":2,"price":99.95},{"sku":"PN0042","qty":-2,"price":9.99}]}
{"order_id":10002,"customer":{"cust_name":"Grace Hopper","country":"US"},"total":-50.00,"weight":0.75,"pay_type":"T","transfer_detail":{"bank_code":"NAVY","transfer_ref":1959},"line_count":1,"order_line":[{"sku":"MOTH01","qty":-1,"price":50.00}]}
{"order_id":10003,"customer":{"cust_name":"Jean Sammet","country":"US"},"total":0.00,"weight":0,"pay_type":"C","card_detail":{"card_last_4":61,"card_expires":130},"line_count":0,"order_line":[]}
`,
  },
  {
    id: 'statement', name: 'Bank statement: three kinds of record in one file', encoding: 'cp1047', recfm: 'f',
    when: "STMT-HEADER: REC-TYPE OF STMT-HEADER = 'H'\nSTMT-ENTRY: REC-TYPE OF STMT-ENTRY = 'E'\nSTMT-TRAILER: OTHER",
    copybook: `01  STMT-HEADER.
    05  REC-TYPE        PIC X.
    05  ACCOUNT-NO      PIC 9(10).
    05  HOLDER          PIC X(21).
01  STMT-ENTRY.
    05  REC-TYPE        PIC X.
    05  BOOKED          PIC 9(8).
    05  AMOUNT          PIC S9(9)V99 COMP-3.
    05  MEMO            PIC X(17).
01  STMT-TRAILER.
    05  REC-TYPE        PIC X.
    05  ENTRIES         PIC 9(5).
    05  CLOSING         PIC S9(9)V99
                        SIGN TRAILING SEPARATE.
    05  FILLER          PIC X(14).
`,
    json: `{"stmt_header":{"rec_type":"H","account_no":4711000815,"holder":"M. Müller & Söhne"}}
{"stmt_entry":{"rec_type":"E","booked":20261130,"amount":-1250.00,"memo":"RENT DECEMBER"}}
{"stmt_entry":{"rec_type":"E","booked":20261201,"amount":4310.55,"memo":"INVOICE 2026-118"}}
{"stmt_trailer":{"rec_type":"T","entries":2,"closing":-318.20}}
`,
  },
  {
    id: 'gnucobol', name: 'A GnuCOBOL file from a PC: ASCII, little-endian COMP-5', encoding: 'ascii', recfm: 'f', when: '',
    copybook: `01  READING.
    05  STATION         PIC X(8).
    05  TAKEN-AT        PIC 9(10).
    05  CELSIUS         PIC S99V9.
    05  PRESSURE        PIC 9(4)V9 COMP-3.
    05  SAMPLES         PIC S9(9) COMP-5.
    05  DRIFT           COMP-2.
`,
    json: `{"station":"ZURICH","taken_at":2026122107,"celsius":-4.5,"pressure":1021.3,"samples":600,"drift":0.015625}
{"station":"LISBON","taken_at":2026122107,"celsius":13.0,"pressure":1018.9,"samples":598,"drift":-0.25}
`,
  },
];
